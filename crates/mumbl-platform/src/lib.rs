mod runtime;

use anyhow::{Context, Result, bail};
pub use runtime::{ensure_runtime_dir, runtime_dir, socket_path};
use serde::{Deserialize, Serialize};
use std::{
    env,
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityReport {
    pub os: String,
    pub architecture: String,
    pub session_type: String,
    pub desktop: String,
    pub display: Option<String>,
    pub wayland_display: Option<String>,
    pub commands: Vec<CommandCapability>,
    pub audio_sources: Vec<AudioSource>,
    pub automatic_delivery: Option<String>,
    pub runtime_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandCapability {
    pub name: String,
    pub available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioSource {
    pub id: String,
    pub name: String,
    pub description: String,
    pub monitor: bool,
}

pub fn command_exists(name: &str) -> bool {
    env::var_os("PATH")
        .is_some_and(|paths| env::split_paths(&paths).any(|p| p.join(name).is_file()))
}

pub fn model_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mumbl/models")
}

pub fn snippets_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mumbl/snippets")
}

pub fn history_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mumbl/history.jsonl")
}

pub fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mumbl/config.json")
}

pub fn doctor() -> CapabilityReport {
    let names = [
        "parec",
        "pactl",
        "pw-record",
        "gst-launch-1.0",
        "xclip",
        "xdotool",
        "wl-copy",
        "wl-paste",
        "wtype",
        "notify-send",
    ];
    let commands = names
        .iter()
        .map(|name| CommandCapability {
            name: (*name).into(),
            available: command_exists(name),
        })
        .collect();
    let session_type = env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into());
    let automatic_delivery = match session_type.as_str() {
        "x11" if command_exists("xclip") && command_exists("xdotool") => {
            Some("x11-clipboard-paste".into())
        }
        "wayland" if command_exists("wl-copy") && command_exists("wtype") => {
            Some("wayland-clipboard-paste".into())
        }
        _ => None,
    };
    CapabilityReport {
        os: env::consts::OS.into(),
        architecture: env::consts::ARCH.into(),
        session_type,
        desktop: env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unknown".into()),
        display: env::var("DISPLAY").ok(),
        wayland_display: env::var("WAYLAND_DISPLAY").ok(),
        commands,
        audio_sources: list_audio_sources(),
        automatic_delivery,
        runtime_dir: runtime_dir(),
    }
}

pub fn list_audio_sources() -> Vec<AudioSource> {
    if let Some(output) = pactl_output(&["-f", "json", "list", "sources"])
        && let Ok(sources) = serde_json::from_str::<Vec<serde_json::Value>>(&output)
    {
        return sources
            .into_iter()
            .filter_map(|source| {
                let id = source.get("index")?.to_string();
                let name = source.get("name")?.as_str()?.to_owned();
                let description = source
                    .get("description")
                    .and_then(|value| value.as_str())
                    .unwrap_or(&name)
                    .to_owned();
                let monitor = source
                    .get("properties")
                    .and_then(|value| value.get("device.class"))
                    .and_then(|value| value.as_str())
                    == Some("monitor")
                    || name.ends_with(".monitor");
                Some(AudioSource {
                    id,
                    name,
                    description,
                    monitor,
                })
            })
            .collect();
    }
    pactl_output(&["list", "short", "sources"])
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let id = fields.next()?.to_string();
            let name = fields.next()?.to_string();
            Some(AudioSource {
                monitor: name.ends_with(".monitor"),
                id,
                description: name.clone(),
                name,
            })
        })
        .collect()
}

pub fn default_audio_source_name() -> Option<String> {
    pactl_output(&["get-default-source"]).map(|name| name.trim().to_owned())
}

fn pactl_output(args: &[&str]) -> Option<String> {
    let mut command = Command::new("pactl");
    command.args(args);
    // Multi-device JSON can exceed the text selection limit.
    bounded_output(command, Duration::from_secs(1), 4 * 1024 * 1024, true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryOutcome {
    Attempted,
    ManualRequired,
    /// Before the paste key the clipboard no longer held the text, or could
    /// not be read. It was left alone, so the text may not be on it.
    ClipboardChanged,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusTarget {
    pub window_id: String,
    /// Human-readable application name (from the X11 window class), when known.
    pub app_name: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

// xdotool prints a nonzero decimal X11 window ID. Only accept that format
// so passing the ID back to windowactivate cannot change its meaning.
fn x11_window_id(value: &str) -> Option<u32> {
    let id = value.parse::<u32>().ok()?;
    (id != 0 && value == id.to_string()).then_some(id)
}

pub fn focused_window() -> Option<FocusTarget> {
    if env::var("XDG_SESSION_TYPE").ok().as_deref() != Some("x11") || !command_exists("xdotool") {
        return None;
    }
    let output = Command::new("xdotool")
        .arg("getactivewindow")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let window_id = std::str::from_utf8(&output.stdout).ok()?.trim();
    let window = x11_window_id(window_id)?;
    Some(FocusTarget {
        window_id: window_id.to_owned(),
        app_name: window_class_name(window),
    })
}

/// Stdout of a helper that must not delay dictation. Reads at most 64 KiB.
fn quick_output(command: Command, timeout: Duration) -> Option<String> {
    bounded_output(command, timeout, 64 * 1024, false)
}

fn bounded_output(
    command: Command,
    timeout: Duration,
    limit: u64,
    require_success: bool,
) -> Option<String> {
    let bytes = bounded_bytes(command, timeout, limit, require_success)?;
    // Untrimmed: a selection's leading indentation and trailing newline matter.
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (!text.trim().is_empty()).then_some(text)
}

fn bounded_bytes(
    mut command: Command,
    timeout: Duration,
    limit: u64,
    require_success: bool,
) -> Option<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.take(limit).read_to_end(&mut bytes);
        let _ = sender.send(bytes);
    });
    let bytes = receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok();
    if require_success && bytes.is_some() {
        if !wait_for_status(child, deadline).ok()? {
            return None;
        }
    } else {
        let _ = child.kill();
        let _ = child.wait();
    }
    bytes
}

/// Whether the X11 clipboard still holds exactly `text`. Reads one byte past
/// it, so a longer clipboard never matches; an unreadable one (an image, a
/// slow owner) counts as changed.
fn x11_clipboard_holds(text: &str) -> bool {
    let mut command = Command::new("xclip");
    command.args(["-o", "-selection", "clipboard"]);
    bounded_bytes(
        command,
        Duration::from_millis(300),
        text.len() as u64 + 1,
        true,
    )
    .is_some_and(|bytes| bytes == text.as_bytes())
}

fn clipboard_holds_text(text: &str) -> bool {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    if session == "wayland" {
        if !command_exists("wl-paste") {
            return false;
        }
        let mut command = Command::new("wl-paste");
        command.arg("--no-newline");
        return bounded_bytes(
            command,
            Duration::from_millis(300),
            text.len() as u64 + 1,
            true,
        )
        .is_some_and(|bytes| bytes == text.as_bytes());
    }
    if (session == "x11" || x_display_available()) && command_exists("xclip") {
        return x11_clipboard_holds(text);
    }
    false
}

/// Reads the current UTF-8 clipboard text, up to 64 KiB, without modifying it.
pub fn clipboard_text() -> Option<String> {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let command = if session == "wayland" && command_exists("wl-paste") {
        let mut command = Command::new("wl-paste");
        command.arg("--no-newline");
        command
    } else if (session == "x11" || x_display_available()) && command_exists("xclip") {
        let mut command = Command::new("xclip");
        command.args(["-o", "-selection", "clipboard"]);
        command
    } else {
        return None;
    };
    bounded_output(command, Duration::from_millis(300), 64 * 1024, true)
}

const MAX_CLIPBOARD_SNAPSHOT_BYTES: u64 = 8 * 1024 * 1024;

/// A bounded snapshot of the user's clipboard for restore after whole-field
/// operations. Non-text formats beyond PNG or oversized payloads degrade
/// safely to `Empty` rather than blocking or corrupting the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardSnapshot {
    Empty,
    Text(String),
    Binary { mime: &'static str, bytes: Vec<u8> },
}

pub fn snapshot_clipboard() -> ClipboardSnapshot {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    if session == "wayland" && command_exists("wl-paste") {
        let mut list = Command::new("wl-paste");
        list.arg("--list-types");
        let types = bounded_output(list, Duration::from_millis(300), 64 * 1024, true);
        if let Some(types) = types {
            let has_text = types.lines().any(|line| {
                let t = line.trim();
                t == "text/plain;charset=utf-8" || t == "text/plain" || t == "UTF8_STRING"
            });
            if has_text {
                let mut cmd = Command::new("wl-paste");
                cmd.arg("--no-newline");
                if let Some(bytes) = bounded_bytes(
                    cmd,
                    Duration::from_millis(400),
                    MAX_CLIPBOARD_SNAPSHOT_BYTES + 1,
                    true,
                ) && bytes.len() as u64 <= MAX_CLIPBOARD_SNAPSHOT_BYTES
                {
                    return ClipboardSnapshot::Text(String::from_utf8_lossy(&bytes).into_owned());
                }
                return ClipboardSnapshot::Empty;
            }
            if types.lines().any(|line| line.trim() == "image/png") {
                let mut cmd = Command::new("wl-paste");
                cmd.args(["--type", "image/png"]);
                if let Some(bytes) = bounded_bytes(
                    cmd,
                    Duration::from_millis(600),
                    MAX_CLIPBOARD_SNAPSHOT_BYTES + 1,
                    true,
                ) && bytes.len() as u64 <= MAX_CLIPBOARD_SNAPSHOT_BYTES
                    && !bytes.is_empty()
                {
                    return ClipboardSnapshot::Binary {
                        mime: "image/png",
                        bytes,
                    };
                }
            }
        }
        return ClipboardSnapshot::Empty;
    }
    if (session == "x11" || x_display_available()) && command_exists("xclip") {
        let mut targets_cmd = Command::new("xclip");
        targets_cmd.args(["-o", "-selection", "clipboard", "-t", "TARGETS"]);
        let targets = bounded_output(targets_cmd, Duration::from_millis(300), 64 * 1024, true);
        let read_text = || {
            let mut cmd = Command::new("xclip");
            cmd.args(["-o", "-selection", "clipboard"]);
            bounded_bytes(
                cmd,
                Duration::from_millis(400),
                MAX_CLIPBOARD_SNAPSHOT_BYTES + 1,
                true,
            )
            .filter(|bytes| bytes.len() as u64 <= MAX_CLIPBOARD_SNAPSHOT_BYTES && !bytes.is_empty())
            .map(|bytes| ClipboardSnapshot::Text(String::from_utf8_lossy(&bytes).into_owned()))
            .unwrap_or(ClipboardSnapshot::Empty)
        };
        if let Some(targets) = targets {
            let has_text = targets.lines().any(|line| {
                let t = line.trim();
                matches!(
                    t,
                    "UTF8_STRING" | "STRING" | "TEXT" | "text/plain" | "text/plain;charset=utf-8"
                )
            });
            if has_text {
                return read_text();
            }
            if targets.lines().any(|line| line.trim() == "image/png") {
                let mut cmd = Command::new("xclip");
                cmd.args(["-o", "-selection", "clipboard", "-t", "image/png"]);
                if let Some(bytes) = bounded_bytes(
                    cmd,
                    Duration::from_millis(600),
                    MAX_CLIPBOARD_SNAPSHOT_BYTES + 1,
                    true,
                ) && bytes.len() as u64 <= MAX_CLIPBOARD_SNAPSHOT_BYTES
                    && !bytes.is_empty()
                {
                    return ClipboardSnapshot::Binary {
                        mime: "image/png",
                        bytes,
                    };
                }
                return ClipboardSnapshot::Empty;
            }
            return ClipboardSnapshot::Empty;
        }
        return read_text();
    }
    ClipboardSnapshot::Empty
}

pub fn restore_clipboard(snapshot: &ClipboardSnapshot) -> Result<()> {
    match snapshot {
        ClipboardSnapshot::Empty => Ok(()),
        ClipboardSnapshot::Text(text) => copy_text(text),
        ClipboardSnapshot::Binary { mime, bytes } => copy_bytes(mime, bytes),
    }
}

fn copy_bytes(mime: &str, bytes: &[u8]) -> Result<()> {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    if session == "wayland" && command_exists("wl-copy") {
        copy_with_args("wl-copy", &["--type", mime], bytes)
    } else if command_exists("xclip") {
        copy_with_args("xclip", &["-selection", "clipboard", "-t", mime], bytes)
    } else {
        bail!("no supported clipboard command found")
    }
}

/// The title of an X11 window, when available.
pub fn window_title(window_id: &str) -> Option<String> {
    if !command_exists("xdotool") {
        return None;
    }
    let mut command = Command::new("xdotool");
    command.args(["getwindowname", window_id]);
    quick_output(command, Duration::from_millis(300)).map(|title| title.trim().to_owned())
}

/// The currently highlighted text (the primary selection), when a helper can
/// read it without changing the clipboard. Reads at most 64 KiB.
pub fn primary_selection() -> Option<String> {
    let wayland = env::var("XDG_SESSION_TYPE").ok().as_deref() == Some("wayland");
    let command = if wayland && command_exists("wl-paste") {
        let mut command = Command::new("wl-paste");
        command.args(["--primary", "--no-newline"]);
        command
    } else if x_display_available() && command_exists("xclip") {
        let mut command = Command::new("xclip");
        command.args(["-o", "-selection", "primary"]);
        command
    } else {
        return None;
    };
    quick_output(command, Duration::from_millis(300))
}

/// X server time at which the current PRIMARY owner took the selection.
/// X11 only; `None` when the owner does not report one.
pub fn primary_selection_time() -> Option<u32> {
    if !x_display_available() || !command_exists("xclip") {
        return None;
    }
    let mut command = Command::new("xclip");
    command.args(["-o", "-selection", "primary", "-t", "TIMESTAMP"]);
    quick_output(command, Duration::from_millis(300))?
        .trim()
        .parse()
        .ok()
        .filter(|&time| time != 0)
}

/// The window's class name (for example `firefox`, `code`), tidied for display.
/// Read from WM_CLASS over X11 directly: xdotool 3.20160805 (Debian, Ubuntu
/// 22.04-26.04) has no `getwindowclassname`, and this needs no extra package.
fn window_class_name(window: u32) -> Option<String> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    let (connection, _) = x11rb::connect(None).ok()?;
    let reply = connection
        // 8192 longs, as Xlib's XGetClassHint reads (BUFSIZ).
        .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 8192)
        .ok()?
        .reply()
        .ok()?;
    // A truncated read would give a partial, wrong class.
    if reply.bytes_after != 0 || reply.format != 8 {
        return None;
    }
    app_name_from_class(&class_from_wm_class(&reply.value)?)
}

/// WM_CLASS holds "instance\0Class\0" in Latin-1 (ICCCM STRING); the class
/// half names the app.
fn class_from_wm_class(value: &[u8]) -> Option<String> {
    let class = value.split(|&b| b == 0).nth(1).filter(|c| !c.is_empty())?;
    Some(class.iter().map(|&b| char::from(b)).collect())
}

fn app_name_from_class(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    // Classes look like "firefox", "Code", "org.gnome.Nautilus", "google-chrome".
    let last = raw.rsplit('.').next().unwrap_or(raw);
    let words: Vec<String> = last
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

pub fn copy_text(text: &str) -> Result<()> {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let command = if session == "wayland" && command_exists("wl-copy") {
        "wl-copy"
    } else if command_exists("xclip") {
        "xclip"
    } else {
        bail!("no supported clipboard command found")
    };
    copy_with_command(command, text)
}

fn copy_with_command(command: &str, text: &str) -> Result<()> {
    if command == "xclip" {
        copy_with_args(command, &["-selection", "clipboard"], text.as_bytes())
    } else {
        copy_with_args(command, &[], text.as_bytes())
    }
}

fn copy_with_args(command: &str, args: &[&str], data: &[u8]) -> Result<()> {
    // A clipboard owner may fork and retain stderr indefinitely. A temporary
    // file lets us inspect failures without waiting for inherited pipe EOF.
    let mut stderr_file = tempfile::tempfile()?;
    let mut child = Command::new(command)
        .args(args)
        .stdin(Stdio::piped())
        .stderr(Stdio::from(stderr_file.try_clone()?))
        .spawn()?;
    child
        .stdin
        .take()
        .context("clipboard stdin unavailable")?
        .write_all(data)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait()? {
            let mut stderr = String::new();
            if !status.success() {
                stderr_file.seek(SeekFrom::Start(0))?;
                stderr_file.take(4096).read_to_string(&mut stderr)?;
                bail!("{command} failed: {}", stderr.trim());
            }
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{command} did not confirm clipboard ownership within 5 seconds");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

enum PasteTarget<'a> {
    Original(Option<&'a FocusTarget>),
    CurrentFocus,
}

/// Intentionally untargeted delivery for `mumblctl test-insert`. The user
/// chooses a field during the countdown, even on X11.
pub fn deliver_text(text: &str) -> Result<DeliveryOutcome> {
    deliver(text, PasteTarget::CurrentFocus, || true, || true)
}

pub fn deliver_text_to(text: &str, target: Option<&FocusTarget>) -> Result<DeliveryOutcome> {
    deliver_text_to_checked(text, target, || true)
}

/// Whether the target is a terminal that pastes the clipboard with
/// Ctrl+Shift+V (Ctrl+V there is readline's quoted-insert). Exact names only,
/// as `app_name_from_class` reports them: xterm and urxvt use other chords.
/// Only X11 reports a focused app, so this is always false on Wayland.
pub fn is_terminal(target: Option<&FocusTarget>) -> bool {
    target
        .and_then(|target| target.app_name.as_deref())
        .is_some_and(|app| {
            let app: String = app.chars().filter(|c| *c != ' ').collect();
            [
                "alacritty",
                "blackbox",
                "console",
                "foot",
                "footclient",
                "ghostty",
                "gnometerminal",
                "gnometerminalserver",
                "guake",
                "kgx",
                "kitty",
                "konsole",
                "lxterminal",
                "mateterminal",
                "ptyxis",
                "qterminal",
                "sakura",
                "st256color",
                "tabby",
                "terminator",
                "terminology",
                "tilix",
                "warp",
                "wezterm",
                "xfce4terminal",
                "yakuake",
            ]
            .iter()
            .any(|name| app.eq_ignore_ascii_case(name))
        })
}

/// Whether pasting can replace highlighted text in the target. No terminal
/// can, including xterm and urxvt, which `is_terminal` leaves out.
pub fn replaces_selection(target: Option<&FocusTarget>) -> bool {
    let other_terminal = target
        .and_then(|target| target.app_name.as_deref())
        .is_some_and(|app| {
            ["XTerm", "UXTerm", "URxvt", "Rxvt"]
                .iter()
                .any(|t| app.eq_ignore_ascii_case(t))
        });
    !is_terminal(target) && !other_terminal
}

/// The X11 paste chord, or None to leave the text on the clipboard. Multi-line
/// text never goes to a terminal automatically: shells without bracketed paste
/// would run each line before the user could review it.
fn x11_paste_keys(terminal: bool, text: &str) -> Option<&'static str> {
    match (terminal, text.contains(['\n', '\r'])) {
        (false, _) => Some("ctrl+v"),
        (true, false) => Some("ctrl+shift+v"),
        (true, true) => None,
    }
}

/// The caller checks its session before clipboard and keyboard side effects.
/// On X11 a missing or invalid original window means clipboard only.
pub fn deliver_text_to_checked(
    text: &str,
    target: Option<&FocusTarget>,
    is_current: impl Fn() -> bool,
) -> Result<DeliveryOutcome> {
    deliver_text_with_paste_check(text, target, is_current, || true)
}

/// Revalidate the destination after copying and activating the window.
/// A failed check leaves the result on the clipboard for manual recovery.
pub fn deliver_text_with_paste_check(
    text: &str,
    target: Option<&FocusTarget>,
    is_current: impl Fn() -> bool,
    can_paste: impl FnOnce() -> bool,
) -> Result<DeliveryOutcome> {
    deliver(text, PasteTarget::Original(target), is_current, can_paste)
}

fn deliver(
    text: &str,
    destination: PasteTarget<'_>,
    is_current: impl Fn() -> bool,
    can_paste: impl FnOnce() -> bool,
) -> Result<DeliveryOutcome> {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let target = match destination {
        PasteTarget::Original(target) => target.filter(|t| x11_window_id(&t.window_id).is_some()),
        PasteTarget::CurrentFocus => None,
    };
    let x11 = session == "x11"
        && (target.is_some() || matches!(destination, PasteTarget::CurrentFocus))
        && command_exists("xdotool");
    let wayland = session == "wayland" && command_exists("wtype");
    let terminal = is_terminal(target);
    // A trailing line break would press Enter in a shell and run the line.
    let text = if terminal {
        text.trim_end_matches(['\n', '\r'])
    } else {
        text
    };
    let keys = x11_paste_keys(terminal, text);
    deliver_with_steps(
        text,
        // A copy-only result leaves focus where the user put it.
        if x11 && keys.is_some() { target } else { None },
        is_current,
        copy_text,
        || thread::sleep(Duration::from_millis(80)),
        |target| {
            let mut command = Command::new("xdotool");
            command.args(["windowactivate", "--sync", &target.window_id]);
            bounded_status(command, Duration::from_secs(2))
        },
        |target| {
            if !can_paste() {
                return false;
            }
            // A refused or stolen activation still exits 0. Check focus last.
            let Some(target) = target else { return true };
            let mut command = Command::new("xdotool");
            command.arg("getactivewindow");
            quick_output(command, Duration::from_millis(300))
                .is_some_and(|active| active.trim() == target.window_id)
        },
        // shortcut: Wayland is unchecked; wl-paste may briefly take focus on
        // compositors without data-control, and only the 80 ms settle races there.
        |text| !(x11 && keys.is_some()) || x11_clipboard_holds(text),
        || {
            if x11 {
                let Some(keys) = keys else { return Ok(false) };
                // Unbounded: killing it between key-down and key-up could leave Ctrl held.
                Ok(Command::new("xdotool")
                    .args(["key", "--clearmodifiers", keys])
                    .status()?
                    .success())
            } else if wayland {
                Ok(Command::new("wtype")
                    .args(["-M", "ctrl", "v", "-m", "ctrl"])
                    .status()?
                    .success())
            } else {
                Ok(false)
            }
        },
    )
}

/// Whether a helper exited successfully within `timeout`; a slow one is killed.
fn bounded_status(mut command: Command, timeout: Duration) -> Result<bool> {
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    wait_for_status(child, Instant::now() + timeout)
}

fn wait_for_status(mut child: std::process::Child, deadline: Instant) -> Result<bool> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[allow(clippy::too_many_arguments)]
fn deliver_with_steps(
    text: &str,
    target: Option<&FocusTarget>,
    is_current: impl Fn() -> bool,
    copy: impl FnOnce(&str) -> Result<()>,
    settle: impl FnOnce(),
    activate: impl FnOnce(&FocusTarget) -> Result<bool>,
    verify_destination: impl FnOnce(Option<&FocusTarget>) -> bool,
    clipboard_holds: impl Fn(&str) -> bool,
    paste: impl FnOnce() -> Result<bool>,
) -> Result<DeliveryOutcome> {
    if !is_current() {
        return Ok(DeliveryOutcome::Cancelled);
    }
    copy(text)?;
    settle();
    if !is_current() {
        return Ok(DeliveryOutcome::Cancelled);
    }
    // A cancel during the (slow) focus steps wins over their failure. A copy
    // made meanwhile is the user's newest: never paste it or claim it is ours.
    let manual = |known_changed: bool| {
        Ok(if !is_current() {
            DeliveryOutcome::Cancelled
        } else if known_changed || !clipboard_holds(text) {
            DeliveryOutcome::ClipboardChanged
        } else {
            DeliveryOutcome::ManualRequired
        })
    };
    if let Some(target) = target
        && !activate(target)?
    {
        return manual(false);
    }
    // Before the focus check, which stays last.
    if !clipboard_holds(text) {
        return manual(true);
    }
    if !verify_destination(target) {
        return manual(false);
    }
    if !is_current() {
        return Ok(DeliveryOutcome::Cancelled);
    }
    if paste()? {
        Ok(DeliveryOutcome::Attempted)
    } else {
        Ok(DeliveryOutcome::ManualRequired)
    }
}

static PROBE_NONCE: AtomicU64 = AtomicU64::new(1);

fn send_key_chord(x11: bool, key: &str) -> Result<bool> {
    if x11 {
        Ok(Command::new("xdotool")
            .args(["key", "--clearmodifiers", &format!("ctrl+{key}")])
            .status()?
            .success())
    } else {
        Ok(Command::new("wtype")
            .args(["-M", "ctrl", key, "-m", "ctrl"])
            .status()?
            .success())
    }
}

fn activate_x11_window(target: &FocusTarget) -> Result<bool> {
    let mut command = Command::new("xdotool");
    command.args(["windowactivate", "--sync", &target.window_id]);
    bounded_status(command, Duration::from_secs(2))
}

fn x11_window_is_active(target: &FocusTarget) -> bool {
    let mut command = Command::new("xdotool");
    command.arg("getactivewindow");
    quick_output(command, Duration::from_millis(300))
        .is_some_and(|active| active.trim() == target.window_id)
}

/// Captures the full contents of the focused text field using Ctrl+A / Ctrl+C
/// and restores the user's prior clipboard immediately afterward. Refuses
/// terminals (where Ctrl+C sends SIGINT) and unknown X11 targets.
pub fn capture_focused_field(
    target: Option<&FocusTarget>,
    is_current: impl Fn() -> bool,
) -> Result<String> {
    if !replaces_selection(target) {
        bail!("Whole-field transform is unavailable in terminals.");
    }
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let x11 = if session == "x11" {
        if !command_exists("xclip") || !command_exists("xdotool") {
            bail!("Whole-field transform on X11 requires xclip and xdotool.");
        }
        true
    } else if session == "wayland" {
        if !command_exists("wl-copy") || !command_exists("wl-paste") || !command_exists("wtype") {
            bail!("Whole-field transform on Wayland requires wl-copy, wl-paste, and wtype.");
        }
        false
    } else {
        bail!("Whole-field transform is unavailable in this desktop session.");
    };
    let valid_target = if x11 {
        let Some(t) = target.filter(|t| x11_window_id(&t.window_id).is_some()) else {
            bail!("Cannot identify the focused window.");
        };
        Some(t)
    } else {
        None
    };
    let nonce = PROBE_NONCE.fetch_add(1, Ordering::Relaxed);
    let sentinel = format!("__mumbl_field_probe_{}_{nonce}__", std::process::id());
    capture_field_with_steps(
        &sentinel,
        valid_target,
        is_current,
        snapshot_clipboard,
        copy_text,
        |snapshot| {
            let _ = restore_clipboard(snapshot);
        },
        activate_x11_window,
        |target| target.is_none_or(x11_window_is_active),
        || {
            if !send_key_chord(x11, "a")? {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(40));
            send_key_chord(x11, "c")
        },
        clipboard_text,
        clipboard_holds_text,
        || thread::sleep(Duration::from_millis(25)),
        16,
    )
}

#[allow(clippy::too_many_arguments)]
fn capture_field_with_steps(
    sentinel: &str,
    target: Option<&FocusTarget>,
    is_current: impl Fn() -> bool,
    snapshot: impl FnOnce() -> ClipboardSnapshot,
    copy: impl FnOnce(&str) -> Result<()>,
    restore: impl FnOnce(&ClipboardSnapshot),
    activate: impl FnOnce(&FocusTarget) -> Result<bool>,
    verify_focus: impl FnOnce(Option<&FocusTarget>) -> bool,
    select_and_copy: impl FnOnce() -> Result<bool>,
    mut read_clipboard: impl FnMut() -> Option<String>,
    clipboard_holds: impl Fn(&str) -> bool,
    mut poll_wait: impl FnMut(),
    max_polls: usize,
) -> Result<String> {
    if !is_current() {
        bail!("Transform cancelled.");
    }
    let saved = snapshot();
    copy(sentinel)?;
    let mut restore_slot = Some(restore);
    let mut restore_if_still = |expected: &str| {
        if clipboard_holds(expected)
            && let Some(restore_fn) = restore_slot.take()
        {
            restore_fn(&saved);
        }
    };
    if let Some(target) = target
        && !activate(target)?
    {
        restore_if_still(sentinel);
        bail!("Focused window could not be activated.");
    }
    if !verify_focus(target) {
        restore_if_still(sentinel);
        bail!("Focused window changed.");
    }
    if !is_current() {
        restore_if_still(sentinel);
        bail!("Transform cancelled.");
    }
    if !select_and_copy()? {
        restore_if_still(sentinel);
        bail!("Could not copy the focused field.");
    }
    let mut captured = None;
    for attempt in 0..max_polls {
        if !is_current() {
            restore_if_still(sentinel);
            bail!("Transform cancelled.");
        }
        if let Some(text) = read_clipboard()
            && text != sentinel
        {
            captured = Some(text);
            break;
        }
        if attempt + 1 < max_polls {
            poll_wait();
        }
    }
    let Some(text) = captured else {
        restore_if_still(sentinel);
        bail!("Focused field is empty or could not be copied.");
    };
    restore_if_still(&text);
    if text.trim().is_empty() {
        bail!("Focused field is empty.");
    }
    Ok(text)
}

/// Replaces the entire focused text field using Ctrl+A / Ctrl+V and restores
/// the user's clipboard after a brief settle period when automatic paste
/// succeeds. Leaves `text` on the clipboard when manual paste is required.
pub fn replace_focused_field(
    text: &str,
    target: Option<&FocusTarget>,
    is_current: impl Fn() -> bool,
    can_paste: impl FnOnce() -> bool,
) -> Result<DeliveryOutcome> {
    if !replaces_selection(target) {
        copy_text(text)?;
        return Ok(DeliveryOutcome::ManualRequired);
    }
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let valid_target = target.filter(|t| x11_window_id(&t.window_id).is_some());
    let x11 = session == "x11" && valid_target.is_some() && command_exists("xdotool");
    let wayland = session == "wayland" && command_exists("wtype");
    if !x11 && !wayland {
        copy_text(text)?;
        return Ok(DeliveryOutcome::ManualRequired);
    }
    replace_field_with_steps(
        text,
        if x11 { valid_target } else { None },
        is_current,
        snapshot_clipboard,
        copy_text,
        |snapshot| {
            let _ = restore_clipboard(snapshot);
        },
        || thread::sleep(Duration::from_millis(80)),
        activate_x11_window,
        |target| {
            if !can_paste() {
                return false;
            }
            target.is_none_or(x11_window_is_active)
        },
        |expected| !x11 || x11_clipboard_holds(expected),
        || {
            if !send_key_chord(x11, "a")? {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(40));
            send_key_chord(x11, "v")
        },
        || thread::sleep(Duration::from_millis(350)),
        clipboard_holds_text,
    )
}

#[allow(clippy::too_many_arguments)]
fn replace_field_with_steps(
    text: &str,
    target: Option<&FocusTarget>,
    is_current: impl Fn() -> bool,
    snapshot: impl FnOnce() -> ClipboardSnapshot,
    copy: impl FnOnce(&str) -> Result<()>,
    restore: impl FnOnce(&ClipboardSnapshot),
    settle_copy: impl FnOnce(),
    activate: impl FnOnce(&FocusTarget) -> Result<bool>,
    verify_destination: impl FnOnce(Option<&FocusTarget>) -> bool,
    clipboard_holds_before_paste: impl Fn(&str) -> bool,
    select_and_paste: impl FnOnce() -> Result<bool>,
    settle_paste: impl FnOnce(),
    clipboard_holds_after_paste: impl Fn(&str) -> bool,
) -> Result<DeliveryOutcome> {
    if !is_current() {
        return Ok(DeliveryOutcome::Cancelled);
    }
    let saved = snapshot();
    copy(text)?;
    settle_copy();
    let mut restore_slot = Some(restore);
    let mut restore_if_still = || {
        if clipboard_holds_after_paste(text)
            && let Some(restore_fn) = restore_slot.take()
        {
            restore_fn(&saved);
        }
    };
    if !is_current() {
        restore_if_still();
        return Ok(DeliveryOutcome::Cancelled);
    }
    let mut manual = |known_changed: bool| {
        Ok(if !is_current() {
            restore_if_still();
            DeliveryOutcome::Cancelled
        } else if known_changed || !clipboard_holds_before_paste(text) {
            DeliveryOutcome::ClipboardChanged
        } else {
            DeliveryOutcome::ManualRequired
        })
    };
    if let Some(target) = target
        && !activate(target)?
    {
        return manual(false);
    }
    if !clipboard_holds_before_paste(text) {
        return manual(true);
    }
    if !verify_destination(target) {
        return manual(false);
    }
    if !is_current() {
        restore_if_still();
        return Ok(DeliveryOutcome::Cancelled);
    }
    if select_and_paste()? {
        settle_paste();
        restore_if_still();
        Ok(DeliveryOutcome::Attempted)
    } else {
        Ok(DeliveryOutcome::ManualRequired)
    }
}

/// Whether an X server (native or XWayland) is reachable from this process.
///
/// `XDG_SESSION_TYPE` says what the login session is, not what the overlay
/// window can use. GNOME and KDE Wayland sessions still export `DISPLAY` for
/// XWayland, and that is enough for `xrandr`/`xdotool` to place the overlay.
pub fn x_display_available() -> bool {
    env::var("DISPLAY").is_ok_and(|display| !display.is_empty())
}

pub fn active_monitor() -> Option<MonitorRect> {
    if !x_display_available() || !command_exists("xrandr") {
        return None;
    }
    let active = focused_window()
        .and_then(|target| window_geometry(&target.window_id))
        .map(|window| (window.x + window.width / 2, window.y + window.height / 2));
    let output = Command::new("xrandr")
        .arg("--listactivemonitors")
        .output()
        .ok()?;
    let monitors: Vec<_> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(parse_monitor_line)
        .collect();
    if let Some((x, y)) = active
        && let Some(monitor) = monitors.iter().find(|monitor| {
            x >= monitor.x
                && x < monitor.x + monitor.width
                && y >= monitor.y
                && y < monitor.y + monitor.height
        })
    {
        return Some(*monitor);
    }
    monitors.into_iter().next()
}

pub fn position_overlay(monitor: MonitorRect) {
    if !x_display_available() || !command_exists("xdotool") {
        return;
    }
    let pid = std::process::id().to_string();
    for _ in 0..30 {
        let search = Command::new("xdotool")
            .args(["search", "--pid", &pid, "--name", "^Mumbl$"])
            .output();
        if let Ok(search) = search
            && let Some(window_id) = String::from_utf8_lossy(&search.stdout).lines().next()
            && let Some(window) = window_geometry(window_id)
        {
            let x = monitor.x + (monitor.width - window.width) / 2;
            let y = monitor.y + monitor.height - window.height - 48;
            let _ = Command::new("xdotool")
                .args(["windowmove", window_id, &x.to_string(), &y.to_string()])
                .status();
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn window_geometry(window_id: &str) -> Option<MonitorRect> {
    let output = Command::new("xdotool")
        .args(["getwindowgeometry", "--shell", window_id])
        .output()
        .ok()?;
    let values = String::from_utf8_lossy(&output.stdout);
    let value = |name: &str| {
        values
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{name}=")))?
            .parse::<i32>()
            .ok()
    };
    Some(MonitorRect {
        x: value("X")?,
        y: value("Y")?,
        width: value("WIDTH")?,
        height: value("HEIGHT")?,
    })
}

fn parse_monitor_line(line: &str) -> Option<MonitorRect> {
    let geometry = line.split_whitespace().find(|field| {
        field.contains('x') && field.contains('/') && (field.contains('+') || field.contains('-'))
    })?;
    let (width, rest) = geometry.split_once('/')?;
    let (_, rest) = rest.split_once('x')?;
    let (height, rest) = rest.split_once('/')?;
    let offset = rest.find(['+', '-'])?;
    let rest = &rest[offset..];
    let second = rest[1..].find(['+', '-'])? + 1;
    Some(MonitorRect {
        x: rest[..second].parse().ok()?,
        y: rest[second..].parse().ok()?,
        width: width.parse().ok()?,
        height: height.parse().ok()?,
    })
}

pub fn notify(summary: &str, body: &str) {
    if command_exists("notify-send") {
        let _ = Command::new("notify-send")
            .args(["--app-name", "Mumbl", summary, body])
            .status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        fs,
    };

    #[test]
    fn parses_xrandr_monitor_geometry() {
        let monitor = parse_monitor_line(" 1: +eDP-1 3840/344x2400/215+1498+2880  eDP-1")
            .expect("monitor geometry");
        assert_eq!(monitor.x, 1498);
        assert_eq!(monitor.y, 2880);
        assert_eq!(monitor.width, 3840);
        assert_eq!(monitor.height, 2400);
    }

    #[test]
    fn parses_negative_xrandr_monitor_offsets() {
        let monitor = parse_monitor_line(" 0: +DP-1 1920/500x1080/300-1920+0 DP-1")
            .expect("monitor geometry");
        assert_eq!(monitor.x, -1920);
        assert_eq!(monitor.y, 0);
    }

    #[test]
    fn clipboard_helper_failure_is_reported() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("failing-copy");
        fs::write(
            &helper,
            b"#!/bin/sh\ncat >/dev/null\necho clipboard-denied >&2\nexit 7\n",
        )
        .unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        // Another test's fork can briefly hold the just-written script open (ETXTBSY).
        let error = (0..50)
            .map(|_| copy_with_command(helper.to_str().unwrap(), "hello").unwrap_err())
            .find(|error| !error.to_string().contains("Text file busy"))
            .unwrap();
        assert!(error.to_string().contains("clipboard-denied"), "{error}");
    }

    #[test]
    fn terminals_paste_with_ctrl_shift_v() {
        let terminal = |class: &str| {
            is_terminal(Some(&FocusTarget {
                window_id: "1".into(),
                app_name: app_name_from_class(class),
            }))
        };
        // WM_CLASS class halves, as X11 reports them.
        for class in [
            "Gnome-terminal",
            "gnome-terminal-server",
            "org.gnome.Ptyxis",
            "org.gnome.Console",
            "konsole",
            "kitty",
            "Alacritty",
            "com.mitchellh.ghostty",
            "org.wezfurlong.wezterm",
            "xfce4-terminal",
            "Tilix",
            "st-256color",
            "kgx",
        ] {
            assert!(terminal(class), "{class}");
        }
        // xterm and urxvt don't bind Ctrl+Shift+V; non-terminals must keep Ctrl+V.
        for class in [
            "XTerm",
            "URxvt",
            "firefox",
            "firefox-terminal",
            "Code",
            "org.gnome.TextEditor",
            "libreoffice-writer",
            "Slack",
        ] {
            assert!(!terminal(class), "{class}");
        }
        assert!(!is_terminal(None));
        let target = |class: &str| FocusTarget {
            window_id: "1".into(),
            app_name: app_name_from_class(class),
        };
        for class in ["XTerm", "URxvt", "Gnome-terminal"] {
            assert!(!replaces_selection(Some(&target(class))), "{class}");
        }
        assert!(replaces_selection(Some(&target("firefox"))));
        assert_eq!(
            class_from_wm_class(b"gnome-terminal-server\0Gnome-terminal\0").as_deref(),
            Some("Gnome-terminal")
        );
        // mumbl's own window has an empty instance half.
        assert_eq!(
            class_from_wm_class(b"\0io.mumbl.Mumbl\0").as_deref(),
            Some("io.mumbl.Mumbl")
        );
        assert_eq!(class_from_wm_class(b"only-instance\0"), None);
        assert_eq!(
            class_from_wm_class(b"cafe\0Caf\xe9\0").as_deref(),
            Some("Caf\u{e9}")
        );
        assert_eq!(x11_paste_keys(false, "a\nb"), Some("ctrl+v"));
        assert_eq!(x11_paste_keys(true, "ls -la"), Some("ctrl+shift+v"));
        assert_eq!(x11_paste_keys(true, "rm -rf build\nls"), None);
        assert_eq!(x11_paste_keys(true, "echo a\recho b"), None);
    }

    #[test]
    fn cancelled_delivery_does_not_touch_clipboard() {
        assert_eq!(
            deliver_text_to_checked("private text", None, || false).unwrap(),
            DeliveryOutcome::Cancelled
        );
    }

    #[test]
    fn cancellation_between_delivery_steps_never_pastes_late() {
        let target = FocusTarget {
            window_id: "42".into(),
            app_name: None,
        };
        for allowed_checks in 0..=3 {
            let checks = Cell::new(0);
            let copies = Cell::new(0);
            let activations = Cell::new(0);
            let pastes = Cell::new(0);
            let outcome = deliver_with_steps(
                "private text",
                Some(&target),
                || {
                    let previous = checks.get();
                    checks.set(previous + 1);
                    previous < allowed_checks
                },
                |_| {
                    copies.set(copies.get() + 1);
                    Ok(())
                },
                || {},
                |_| {
                    activations.set(activations.get() + 1);
                    Ok(true)
                },
                |_| true,
                |_| true,
                || {
                    pastes.set(pastes.get() + 1);
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(copies.get(), usize::from(allowed_checks > 0));
            assert_eq!(activations.get(), usize::from(allowed_checks > 1));
            assert_eq!(pastes.get(), usize::from(allowed_checks > 2));
            assert_eq!(
                outcome,
                if allowed_checks == 3 {
                    DeliveryOutcome::Attempted
                } else {
                    DeliveryOutcome::Cancelled
                }
            );
        }
    }

    #[test]
    fn failed_activation_and_paste_require_manual_delivery() {
        let target = FocusTarget {
            window_id: "42".into(),
            app_name: None,
        };
        let pasted = Cell::new(false);
        let outcome = deliver_with_steps(
            "text",
            Some(&target),
            || true,
            |_| Ok(()),
            || {},
            |_| Ok(false),
            |_| true,
            |_| true,
            || {
                pasted.set(true);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::ManualRequired);
        assert!(!pasted.get());

        // A copy made during a failed activation must not be called ours.
        let outcome = deliver_with_steps(
            "text",
            Some(&target),
            || true,
            |_| Ok(()),
            || {},
            |_| Ok(false),
            |_| true,
            |_| false,
            || panic!("never paste after a failed activation"),
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::ClipboardChanged);

        let outcome = deliver_with_steps(
            "text",
            None,
            || true,
            |_| Ok(()),
            || {},
            |_| Ok(true),
            |_| true,
            |_| true,
            || Ok(false),
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::ManualRequired);
    }

    #[test]
    fn selection_change_during_copy_or_activation_prevents_paste() {
        let target = FocusTarget {
            window_id: "42".into(),
            app_name: None,
        };
        for destination in [None, Some(&target)] {
            let changed = Cell::new(false);
            let outcome = deliver_with_steps(
                "rewrite",
                destination,
                || true,
                |_| {
                    changed.set(destination.is_none());
                    Ok(())
                },
                || {},
                |_| {
                    changed.set(true);
                    Ok(true)
                },
                |_| !changed.get(),
                |_| true,
                || panic!("never paste over another highlight"),
            )
            .unwrap();
            assert_eq!(outcome, DeliveryOutcome::ManualRequired);
        }
    }

    #[test]
    fn activation_that_leaves_another_window_focused_never_pastes() {
        let target = FocusTarget {
            window_id: "42".into(),
            app_name: None,
        };
        let pasted = Cell::new(false);
        let outcome = deliver_with_steps(
            "text",
            Some(&target),
            || true,
            |_| Ok(()),
            || {},
            |_| Ok(true),
            |target| target.is_some_and(|target| target.window_id == "7"),
            |_| true,
            || {
                pasted.set(true);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::ManualRequired);
        assert!(!pasted.get());
    }

    #[test]
    fn clipboard_change_during_activation_skips_paste_unless_cancelled() {
        let target = FocusTarget {
            window_id: "42".into(),
            app_name: None,
        };
        // (user copied meanwhile, cancelled at the clipboard check, outcome)
        for (copied, cancelled, expected) in [
            (false, false, DeliveryOutcome::Attempted),
            (true, false, DeliveryOutcome::ClipboardChanged),
            (true, true, DeliveryOutcome::Cancelled),
            (false, true, DeliveryOutcome::Cancelled),
        ] {
            let clipboard = RefCell::new(String::new());
            let pasted = RefCell::new(None);
            let checked = Cell::new(false);
            let outcome = deliver_with_steps(
                "DICTATION",
                Some(&target),
                || !(cancelled && checked.get()),
                |text| {
                    *clipboard.borrow_mut() = text.to_owned();
                    Ok(())
                },
                || {},
                |_| {
                    if copied {
                        *clipboard.borrow_mut() = "NEW COPY".into();
                    }
                    Ok(true)
                },
                |_| true,
                |text| {
                    checked.set(true);
                    *clipboard.borrow() == text
                },
                || {
                    *pasted.borrow_mut() = Some(clipboard.borrow().clone());
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(outcome, expected, "copied={copied}, cancelled={cancelled}");
            let expected_paste =
                (expected == DeliveryOutcome::Attempted).then(|| "DICTATION".into());
            assert_eq!(*pasted.borrow(), expected_paste);
            // The newer copy is never overwritten.
            let held = if copied { "NEW COPY" } else { "DICTATION" };
            assert_eq!(*clipboard.borrow(), held);
        }
    }

    #[test]
    fn slow_delivery_helper_is_killed_at_timeout() {
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 2"]);
        let start = Instant::now();
        assert!(!bounded_status(command, Duration::from_millis(30)).unwrap());
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(bounded_status(Command::new("true"), Duration::from_secs(2)).unwrap());
    }

    #[test]
    fn screen_context_helper_is_bounded_by_timeout() {
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 2"]);
        let start = Instant::now();
        assert!(quick_output(command, Duration::from_millis(30)).is_none());
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn device_probe_drops_stdout_from_a_failed_command() {
        let mut failed = Command::new("sh");
        failed.args(["-c", "printf 'stale-device'; exit 1"]);
        assert!(bounded_output(failed, Duration::from_secs(2), 1024, true).is_none());
        let mut ok = Command::new("sh");
        ok.args(["-c", "printf 'default-device'"]);
        assert_eq!(
            bounded_output(ok, Duration::from_secs(2), 1024, true).as_deref(),
            Some("default-device")
        );
    }

    #[test]
    fn helper_output_keeps_selection_whitespace() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf '  indented line\\n'"]);
        assert_eq!(
            quick_output(command, Duration::from_secs(2)).as_deref(),
            Some("  indented line\n")
        );
        let mut blank = Command::new("sh");
        blank.args(["-c", "printf ' \\n'"]);
        assert!(quick_output(blank, Duration::from_secs(2)).is_none());
    }

    #[test]
    fn whole_field_capture_uses_sentinel_and_restores_clipboard() {
        let target = FocusTarget {
            window_id: "42".into(),
            app_name: Some("Firefox".into()),
        };
        // Happy path: sentinel replaced by field text, then original clipboard restored.
        let clipboard = RefCell::new("original clip".to_owned());
        let captured = capture_field_with_steps(
            "__sentinel__",
            Some(&target),
            || true,
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| {
                if let ClipboardSnapshot::Text(t) = snap {
                    *clipboard.borrow_mut() = t.clone();
                }
            },
            |_| Ok(true),
            |_| true,
            || {
                *clipboard.borrow_mut() = "field draft".into();
                Ok(true)
            },
            || Some(clipboard.borrow().clone()),
            |expected| *clipboard.borrow() == expected,
            || {},
            4,
        )
        .unwrap();
        assert_eq!(captured, "field draft");
        assert_eq!(*clipboard.borrow(), "original clip");

        // Empty field: sentinel unchanged -> error AND original clipboard restored.
        let clipboard = RefCell::new("keep me".to_owned());
        let err = capture_field_with_steps(
            "__sentinel__",
            Some(&target),
            || true,
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| {
                if let ClipboardSnapshot::Text(t) = snap {
                    *clipboard.borrow_mut() = t.clone();
                }
            },
            |_| Ok(true),
            |_| true,
            || Ok(true),
            || Some(clipboard.borrow().clone()),
            |expected| *clipboard.borrow() == expected,
            || {},
            2,
        )
        .unwrap_err();
        assert!(err.to_string().contains("empty"), "{err}");
        assert_eq!(*clipboard.borrow(), "keep me");

        // Terminal targets are always rejected before touching clipboard or keys.
        let terminal = FocusTarget {
            window_id: "42".into(),
            app_name: Some("Gnome Terminal".into()),
        };
        let err = capture_focused_field(Some(&terminal), || true).unwrap_err();
        assert!(err.to_string().contains("terminal"), "{err}");
    }

    #[test]
    fn whole_field_replace_restores_clipboard_on_paste_and_keeps_on_manual() {
        let target = FocusTarget {
            window_id: "42".into(),
            app_name: Some("Firefox".into()),
        };
        // Attempted paste restores user's original clipboard after settle.
        let clipboard = RefCell::new("user clip".to_owned());
        let pasted = RefCell::new(None);
        let outcome = replace_field_with_steps(
            "Rewritten.",
            Some(&target),
            || true,
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| {
                if let ClipboardSnapshot::Text(t) = snap {
                    *clipboard.borrow_mut() = t.clone();
                }
            },
            || {},
            |_| Ok(true),
            |_| true,
            |expected| *clipboard.borrow() == expected,
            || {
                *pasted.borrow_mut() = Some(clipboard.borrow().clone());
                Ok(true)
            },
            || {},
            |expected| *clipboard.borrow() == expected,
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::Attempted);
        assert_eq!(pasted.borrow().as_deref(), Some("Rewritten."));
        assert_eq!(*clipboard.borrow(), "user clip");

        // If user copied something else during paste settle, do NOT overwrite it.
        let clipboard = RefCell::new("user clip".to_owned());
        let outcome = replace_field_with_steps(
            "Rewritten.",
            Some(&target),
            || true,
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| {
                if let ClipboardSnapshot::Text(t) = snap {
                    *clipboard.borrow_mut() = t.clone();
                }
            },
            || {},
            |_| Ok(true),
            |_| true,
            |expected| *clipboard.borrow() == expected,
            || Ok(true),
            || {
                *clipboard.borrow_mut() = "newer user copy".into();
            },
            |expected| *clipboard.borrow() == expected,
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::Attempted);
        assert_eq!(*clipboard.borrow(), "newer user copy");

        // ManualRequired keeps the rewritten text on the clipboard for manual paste.
        let clipboard = RefCell::new("user clip".to_owned());
        let outcome = replace_field_with_steps(
            "Rewritten.",
            Some(&target),
            || true,
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| {
                if let ClipboardSnapshot::Text(t) = snap {
                    *clipboard.borrow_mut() = t.clone();
                }
            },
            || {},
            |_| Ok(true),
            |_| false,
            |expected| *clipboard.borrow() == expected,
            || panic!("never paste when destination check failed"),
            || {},
            |expected| *clipboard.borrow() == expected,
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::ManualRequired);
        assert_eq!(*clipboard.borrow(), "Rewritten.");
    }
}
