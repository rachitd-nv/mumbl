//! Wayland paste through the xdg-desktop-portal RemoteDesktop interface, for
//! compositors without the virtual-keyboard protocol `wtype` needs (GNOME, KDE).

use anyhow::{Context, Result, bail};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

const DESTINATION: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
const KEYBOARD: u32 = 1;
/// Keep access until revoked (RemoteDesktop version 2 and later).
const PERSIST_UNTIL_REVOKED: u32 = 2;
const KEYSYM_CONTROL_L: i32 = 0xffe3;
const KEYSYM_V: i32 = 0x76;
/// A start that answers this fast showed no consent dialog, so focus is still
/// on the field the user is dictating into.
const SILENT_START: Duration = Duration::from_secs(1);

struct Session {
    // The portal closes the session when this connection drops.
    connection: Connection,
    handle: OwnedObjectPath,
}

/// Kept for the whole run: a closed session would ask again on portals
/// without restore tokens.
static SESSION: Mutex<Option<Session>> = Mutex::new(None);
/// A session start (and maybe its consent dialog) is outstanding.
static STARTING: AtomicBool = AtomicBool::new(false);
/// The user said no; don't ask again until Mumbl restarts.
static REFUSED: AtomicBool = AtomicBool::new(false);
static TOKEN: AtomicU64 = AtomicU64::new(1);

/// Whether the portal offers keyboard input and the user hasn't refused it.
/// Bounded: D-Bus activation of a missing portal can hang for 25 s.
pub fn keyboard_available() -> bool {
    !REFUSED.load(Ordering::SeqCst)
        && bounded(Duration::from_secs(2), || {
            let connection = connect()?;
            let portal = Proxy::new(&connection, DESTINATION, PATH, REMOTE_DESKTOP)?;
            Ok(portal.get_property::<u32>("AvailableDeviceTypes")? & KEYBOARD != 0)
        })
        .unwrap_or(false)
}

/// Presses Ctrl+V through the portal. `false` leaves the text for a manual
/// paste: the first take while the desktop asks "Allow remote interaction?"
/// is never pasted, because the dialog has taken focus. Takes after the user
/// allows it paste normally.
pub fn paste(is_current: impl Fn() -> bool) -> bool {
    let ready = has_session() || (start_in_background() && wait_for_session(SILENT_START));
    if !ready {
        return false;
    }
    let slot = SESSION.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(session) = slot.as_ref() else {
        return false;
    };
    if !is_current() {
        return false;
    }
    let (sent_v, result) = press_ctrl_v(session);
    if let Err(error) = result {
        eprintln!("mumbl: Remote Desktop portal paste failed: {error:#}");
        // Restarted on the next take.
        drop(slot);
        *SESSION.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
    // Once V went down the text may be in, so a retry would paste it twice.
    sent_v
}

fn has_session() -> bool {
    SESSION
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some()
}

/// Starts one session at a time on its own thread, so a consent dialog never
/// holds up delivery. `false` when the portal can't be used.
fn start_in_background() -> bool {
    if STARTING.swap(true, Ordering::SeqCst) {
        return true;
    }
    if !keyboard_available() {
        STARTING.store(false, Ordering::SeqCst);
        return false;
    }
    thread::spawn(|| {
        match start_session() {
            Ok(session) => *SESSION.lock().unwrap_or_else(PoisonError::into_inner) = Some(session),
            Err(error) => eprintln!("mumbl: Remote Desktop portal paste unavailable: {error:#}"),
        }
        STARTING.store(false, Ordering::SeqCst);
    });
    true
}

fn wait_for_session(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if has_session() {
            return true;
        }
        if !STARTING.load(Ordering::SeqCst) {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
    false
}

/// A session-bus connection whose method calls can't hang delivery.
fn connect() -> Result<Connection> {
    Ok(zbus::blocking::connection::Builder::session()?
        .method_timeout(Duration::from_secs(2))
        .build()?)
}

/// Returns whether V-down was sent, and any error.
fn press_ctrl_v(session: &Session) -> (bool, Result<()>) {
    let Ok(portal) = Proxy::new(&session.connection, DESTINATION, PATH, REMOTE_DESKTOP) else {
        return (false, Err(anyhow::anyhow!("no RemoteDesktop proxy")));
    };
    let key = |keysym: i32, pressed: u32| {
        portal.call_method(
            "NotifyKeyboardKeysym",
            &(
                &session.handle,
                HashMap::<&str, Value>::new(),
                keysym,
                pressed,
            ),
        )
    };
    if let Err(error) = key(KEYSYM_CONTROL_L, 1) {
        return (false, Err(error.into()));
    }
    let sent_v = key(KEYSYM_V, 1).is_ok();
    let v_up = if sent_v {
        key(KEYSYM_V, 0).map(drop)
    } else {
        Ok(())
    };
    // Always let go of Ctrl, even when V failed.
    let control_up = key(KEYSYM_CONTROL_L, 0).map(drop);
    let result = if sent_v {
        v_up.and(control_up).map_err(Into::into)
    } else {
        Err(anyhow::anyhow!("V was not pressed"))
    };
    (sent_v, result)
}

fn start_session() -> Result<Session> {
    let connection = connect()?;
    let portal = Proxy::new(&connection, DESTINATION, PATH, REMOTE_DESKTOP)?;
    let version = portal.get_property::<u32>("version").unwrap_or(1);

    let results = request(&connection, &portal, "CreateSession", |token| {
        (HashMap::from([
            ("handle_token", Value::from(token.clone())),
            ("session_handle_token", Value::from(token)),
        ]),)
    })?;
    let handle = results
        .get("session_handle")
        .context("portal returned no session")?;
    // The spec says `o`; xdg-desktop-portal sends `s`.
    let handle = match &**handle {
        Value::ObjectPath(path) => OwnedObjectPath::from(path.clone()),
        Value::Str(path) => ObjectPath::try_from(path.as_str())?.into(),
        _ => bail!("portal returned a malformed session"),
    };

    let saved = token_path().and_then(|path| std::fs::read_to_string(path).ok());
    request(&connection, &portal, "SelectDevices", |token| {
        let mut options = HashMap::from([
            ("handle_token", Value::from(token)),
            ("types", Value::from(KEYBOARD)),
        ]);
        if version >= 2 {
            options.insert("persist_mode", Value::from(PERSIST_UNTIL_REVOKED));
            if let Some(saved) = &saved {
                options.insert("restore_token", Value::from(saved.trim().to_owned()));
            }
        }
        (&handle, options)
    })?;
    let results = request(&connection, &portal, "Start", |token| {
        (
            &handle,
            "",
            HashMap::from([("handle_token", Value::from(token))]),
        )
    })?;
    let devices = results
        .get("devices")
        .and_then(|d| u32::try_from(d).ok())
        .unwrap_or(0);
    if devices & KEYBOARD == 0 {
        bail!("keyboard access was not granted");
    }
    // Tokens are single-use: each start hands out the next one.
    if let Some(Ok(token)) = results
        .get("restore_token")
        .map(|t| String::try_from(t.clone()))
        && let Some(path) = token_path()
        && let Err(error) = save_token(&path, &token)
    {
        eprintln!("mumbl: could not keep the Remote Desktop permission: {error:#}");
    }
    Ok(Session { connection, handle })
}

/// Calls a portal method that answers through a Request object's Response signal.
fn request<B>(
    connection: &Connection,
    portal: &Proxy,
    method: &str,
    body: impl FnOnce(String) -> B,
) -> Result<HashMap<String, OwnedValue>>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let token = format!("mumbl{}", TOKEN.fetch_add(1, Ordering::Relaxed));
    let sender = connection
        .unique_name()
        .context("no D-Bus unique name")?
        .to_string();
    // Subscribe before calling, so a fast answer isn't missed.
    let path = request_path(&sender, &token);
    let request = Proxy::new(
        connection,
        DESTINATION,
        path.as_str(),
        "org.freedesktop.portal.Request",
    )?;
    let mut responses = request.receive_signal("Response")?;
    portal.call_method(method, &body(token))?;
    let response = responses.next().context("portal closed the request")?;
    let (code, results): (u32, HashMap<String, OwnedValue>) = response.body().deserialize()?;
    match code {
        0 => Ok(results),
        1 => {
            REFUSED.store(true, Ordering::SeqCst);
            bail!("{method} was refused")
        }
        _ => bail!("{method} failed"),
    }
}

/// The Request object path the portal will use, per the xdg-desktop-portal spec.
fn request_path(sender: &str, token: &str) -> String {
    format!(
        "{PATH}/request/{}/{token}",
        sender.trim_start_matches(':').replace('.', "_")
    )
}

fn token_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("mumbl/portal-restore-token"))
}

/// Written atomically and private (0600): the token grants keyboard input.
fn save_token(path: &Path, token: &str) -> Result<()> {
    let dir = path.parent().context("token path has no folder")?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut file, token.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

fn bounded<T: Send + 'static>(
    timeout: Duration,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(work());
    });
    receiver
        .recv_timeout(timeout)
        .context("the Remote Desktop portal did not answer")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_path_follows_the_portal_spec() {
        assert_eq!(
            request_path(":1.42", "mumbl7"),
            "/org/freedesktop/portal/desktop/request/1_42/mumbl7"
        );
    }

    #[test]
    fn restore_token_is_private_and_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mumbl/portal-restore-token");
        save_token(&path, "first").unwrap();
        save_token(&path, "second").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn bounded_gives_up_on_a_hung_call() {
        let result = bounded(Duration::from_millis(20), || {
            thread::sleep(Duration::from_secs(1));
            Ok(())
        });
        assert!(result.is_err());
    }
}
