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
    time::Duration,
};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

const DESTINATION: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
const KEYBOARD: u32 = 1;
/// Keep access until revoked (RemoteDesktop version 2 and later).
const PERSIST_UNTIL_REVOKED: u32 = 2;
const KEYSYM_CONTROL_L: i32 = 0xffe3;
const KEYSYM_V: i32 = 0x76;

struct Session {
    // The portal closes the session when this connection drops.
    connection: Connection,
    handle: OwnedObjectPath,
    /// A restore token was saved, so the next session starts without a prompt.
    restorable: bool,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
/// The user said no; don't ask again until Mumbl restarts.
static REFUSED: AtomicBool = AtomicBool::new(false);
static TOKEN: AtomicU64 = AtomicU64::new(1);

/// Whether the portal offers keyboard input. Bounded: D-Bus activation of a
/// missing portal can otherwise hang for the bus's 25 s default.
pub fn keyboard_available() -> bool {
    bounded(Duration::from_secs(2), || {
        let connection = Connection::session()?;
        let portal = Proxy::new(&connection, DESTINATION, PATH, REMOTE_DESKTOP)?;
        Ok(portal.get_property::<u32>("AvailableDeviceTypes")? & KEYBOARD != 0)
    })
    .unwrap_or(false)
}

/// Presses Ctrl+V through the portal. The first call may show the desktop's
/// "Allow remote interaction" dialog. `false` leaves the text for a manual paste.
pub fn paste() -> bool {
    if REFUSED.load(Ordering::SeqCst) {
        return false;
    }
    let mut slot = SESSION.lock().unwrap_or_else(PoisonError::into_inner);
    if slot.is_none() && !keyboard_available() {
        return false;
    }
    if slot.is_none() {
        // Long enough to answer the consent dialog, not forever.
        match bounded(Duration::from_secs(60), start_session) {
            Ok(session) => *slot = Some(session),
            Err(error) => {
                eprintln!("mumbl: Remote Desktop portal paste unavailable: {error:#}");
                return false;
            }
        }
    }
    let session = slot.as_ref().expect("session just started");
    let pressed = press_ctrl_v(session);
    // A failed session is restarted next time; a restorable one is closed so
    // GNOME's "remote interaction" indicator doesn't stay on between takes.
    // Dropping the connection closes the portal session.
    if pressed.is_err() || session.restorable {
        *slot = None;
    }
    match pressed {
        Ok(()) => true,
        Err(error) => {
            eprintln!("mumbl: Remote Desktop portal paste failed: {error:#}");
            false
        }
    }
}

fn press_ctrl_v(session: &Session) -> Result<()> {
    let portal = Proxy::new(&session.connection, DESTINATION, PATH, REMOTE_DESKTOP)?;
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
    key(KEYSYM_CONTROL_L, 1)?;
    let v = key(KEYSYM_V, 1).and_then(|_| key(KEYSYM_V, 0));
    // Always let go of Ctrl, even when V failed.
    let control = key(KEYSYM_CONTROL_L, 0);
    v?;
    control?;
    Ok(())
}

fn start_session() -> Result<Session> {
    let connection = Connection::session()?;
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
        .cloned()
        .context("portal returned no session")?;
    let handle = OwnedObjectPath::try_from(String::try_from(handle)?)?;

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
    let restorable = match results
        .get("restore_token")
        .map(|t| String::try_from(t.clone()))
    {
        Some(Ok(token)) => token_path().is_some_and(|path| save_token(&path, &token).is_ok()),
        _ => false,
    };
    Ok(Session {
        connection,
        handle,
        restorable,
    })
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
