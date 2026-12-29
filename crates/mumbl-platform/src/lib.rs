mod portal;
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
    /// Muted, or its active port reports nothing plugged in (an empty jack).
    #[serde(default)]
    pub unusable: bool,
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
    let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unknown".into());
    let automatic_delivery = automatic_delivery(
        &session_type,
        &desktop,
        command_exists,
        portal::keyboard_available,
    );
    CapabilityReport {
        os: env::consts::OS.into(),
        architecture: env::consts::ARCH.into(),
        session_type,
        desktop,
        display: env::var("DISPLAY").ok(),
        wayland_display: env::var("WAYLAND_DISPLAY").ok(),
        commands,
        audio_sources: list_audio_sources(),
        automatic_delivery,
        runtime_dir: runtime_dir(),
    }
}

/// How a transcript reaches the focused app. GNOME and KDE lack the virtual
/// keyboard `wtype` needs, so the RemoteDesktop portal pastes there.
fn automatic_delivery(
    session: &str,
    desktop: &str,
    has: impl Fn(&str) -> bool,
    portal_keyboard: impl FnOnce() -> bool,
) -> Option<String> {
    match session {
        "x11" if has("xclip") && has("xdotool") => Some("x11-clipboard-paste".into()),
        "wayland" if has("wl-copy") => {
            let no_virtual_keyboard = desktop
                .split(':')
                .any(|d| d.eq_ignore_ascii_case("GNOME") || d.eq_ignore_ascii_case("KDE"));
            if has("wtype") && !no_virtual_keyboard {
                Some("wayland-clipboard-paste".into())
            } else if portal_keyboard() {
                Some("wayland-portal-paste".into())
            } else if has("wtype") {
                Some("wayland-clipboard-paste".into())
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn list_audio_sources() -> Vec<AudioSource> {
    if let Some(sources) = pactl_output(&["-f", "json", "list", "sources"])
        .and_then(|output| parse_sources_json(&output))
    {
        return sources;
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
                // Without JSON nothing says the mic works; never pick it automatically.
                unusable: true,
                id,
                description: name.clone(),
                name,
            })
        })
        .collect()
}

/// Sources from `pactl -f json list sources`; `None` if it isn't that JSON.
fn parse_sources_json(output: &str) -> Option<Vec<AudioSource>> {
    let sources = serde_json::from_str::<Vec<serde_json::Value>>(output).ok()?;
    Some(
        sources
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
                let active = source.get("active_port").and_then(|p| p.as_str());
                let unusable = source
                    .get("ports")
                    .and_then(|ports| ports.as_array())
                    .and_then(|ports| {
                        ports.iter().find(|p| {
                            active.is_some() && p.get("name").and_then(|n| n.as_str()) == active
                        })
                    })
                    .and_then(|port| port.get("availability"))
                    .and_then(|a| a.as_str())
                    == Some("not available")
                    || source.get("mute").and_then(|m| m.as_bool()) == Some(true);
                Some(AudioSource {
                    id,
                    name,
                    description,
                    monitor,
                    unusable,
                })
            })
            .collect(),
    )
}

pub fn default_audio_source_name() -> Option<String> {
    pactl_output(&["get-default-source"]).map(|name| name.trim().to_owned())
}

/// The default output's mute switch and raw per-channel volumes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkState {
    pub name: String,
    pub muted: bool,
    pub volumes: Vec<u32>,
}

pub fn default_sink_name() -> Option<String> {
    pactl_output(&["get-default-sink"]).map(|name| name.trim().to_owned())
}

pub fn default_sink_state() -> Option<SinkState> {
    sink_state(default_sink_name()?)
}

/// `None` once the output is gone, such as unplugged headphones.
pub fn sink_state(name: String) -> Option<SinkState> {
    let muted = pactl_output(&["get-sink-mute", &name])?;
    let volumes = parse_sink_volumes(&pactl_output(&["get-sink-volume", &name])?)?;
    Some(SinkState {
        muted: muted.trim() == "Mute: yes",
        volumes,
        name,
    })
}

/// Reads `Volume: front-left: 65536 / 100% / 0.00 dB,   front-right: …`.
pub fn parse_sink_volumes(output: &str) -> Option<Vec<u32>> {
    let line = output.lines().next()?.strip_prefix("Volume:")?;
    let volumes = line
        .split(',')
        .map(|channel| {
            channel
                .split('/')
                .next()?
                .rsplit(':')
                .next()?
                .trim()
                .parse()
                .ok()
        })
        .collect::<Option<Vec<u32>>>()?;
    (!volumes.is_empty()).then_some(volumes)
}

pub fn set_sink_mute(name: &str, muted: bool) -> bool {
    pactl_run(&["set-sink-mute", name, if muted { "1" } else { "0" }])
}

pub fn set_sink_volumes(name: &str, volumes: &[u32]) -> bool {
    let volumes: Vec<String> = volumes.iter().map(u32::to_string).collect();
    let mut args = vec!["set-sink-volume", name];
    args.extend(volumes.iter().map(String::as_str));
    pactl_run(&args)
}

/// Media players on the session bus, by unique bus name (`:1.107`), so a
/// player that closes and is replaced under the same well-known name is never
/// mistaken for it. Empty without `dbus-send`.
pub fn mpris_players() -> Vec<String> {
    let bus = |args: &[&str]| {
        let mut all = vec!["--dest=org.freedesktop.DBus", "/org/freedesktop/DBus"];
        all.extend_from_slice(args);
        dbus_send(&all).map(|out| parse_dbus_strings(&out))
    };
    let mut owners = Vec::new();
    for name in bus(&["org.freedesktop.DBus.ListNames"]).unwrap_or_default() {
        // playerctld mirrors another player, so acting on it would act twice.
        if !name.starts_with("org.mpris.MediaPlayer2.")
            || name == "org.mpris.MediaPlayer2.playerctld"
        {
            continue;
        }
        let owner = bus(&[
            "org.freedesktop.DBus.GetNameOwner",
            &format!("string:{name}"),
        ])
        .and_then(|out| out.into_iter().next());
        // One player can own several names.
        if let Some(owner) = owner.filter(|o| !owners.contains(o)) {
            owners.push(owner);
        }
    }
    owners
}

/// `Playing`, `Paused` or `Stopped`; `None` if the player is gone or slow.
pub fn mpris_status(player: &str) -> Option<String> {
    let out = dbus_send(&[
        &format!("--dest={player}"),
        "/org/mpris/MediaPlayer2",
        "org.freedesktop.DBus.Properties.Get",
        "string:org.mpris.MediaPlayer2.Player",
        "string:PlaybackStatus",
    ])?;
    parse_dbus_strings(&out).into_iter().next()
}

/// Calls `Pause` or `Play` on a player; whether it answered in time.
pub fn mpris_call(player: &str, method: &str) -> bool {
    dbus_send(&[
        &format!("--dest={player}"),
        "/org/mpris/MediaPlayer2",
        &format!("org.mpris.MediaPlayer2.Player.{method}"),
    ])
    .is_some()
}

fn dbus_send(args: &[&str]) -> Option<String> {
    let mut command = Command::new("dbus-send");
    command
        .args(["--session", "--print-reply", "--reply-timeout=1000"])
        .args(args);
    // A void reply still prints its header line, so success is never empty.
    bounded_output(command, Duration::from_secs(1), 64 * 1024, true)
}

/// The `string "…"` values in `dbus-send --print-reply` output, in order.
fn parse_dbus_strings(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let value = line.trim().split_once("string \"")?.1;
            Some(value.strip_suffix('"')?.to_owned())
        })
        .collect()
}

/// Whether output `name` plays through headphones or a headset. `false`
/// when unsure, so the sound is still quieted.
pub fn sink_uses_headphones(name: &str) -> bool {
    pactl_output(&["-f", "json", "list", "sinks"])
        .is_some_and(|output| parse_headphone_sink(&output, name))
}

/// Reads `pactl -f json list sinks`: the active port's type or name, else
/// the device's form factor (set for Bluetooth and USB headsets).
fn parse_headphone_sink(output: &str, name: &str) -> bool {
    let Ok(sinks) = serde_json::from_str::<Vec<serde_json::Value>>(output) else {
        return false;
    };
    let Some(sink) = sinks.iter().find(|s| s["name"].as_str() == Some(name)) else {
        return false;
    };
    let active = sink["active_port"].as_str();
    let port = sink["ports"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|port| active.is_some() && port["name"].as_str() == active);
    match port.and_then(|p| p["type"].as_str()) {
        Some("Headphones" | "Headset") => return true,
        Some("Speaker") => return false,
        _ => {}
    }
    let named = active.is_some_and(|n| {
        let n = n.to_ascii_lowercase();
        n.contains("headphone") || n.contains("headset")
    });
    let form = sink["properties"]["device.form_factor"].as_str();
    named || matches!(form, Some("headphone" | "headset" | "hands-free"))
}

/// PipeWire names Bluetooth inputs `bluez_input.*`, PulseAudio `bluez_source.*`.
pub fn is_bluetooth_source(name: &str) -> bool {
    name.starts_with("bluez_input.") || name.starts_with("bluez_source.")
}

/// A wired or built-in microphone to record from instead of a Bluetooth
/// system default, which would switch the headset to low-quality call audio.
/// `None` keeps the system default.
pub fn non_bluetooth_default_source() -> Option<String> {
    let default = default_audio_source_name()?;
    if !is_bluetooth_source(&default) {
        return None;
    }
    pick_non_bluetooth_source(&list_audio_sources())
}

/// The first sound-card input (built-in, USB or other wired) that is
/// unmuted and plugged in. Virtual sources such as noise filters may record the headset.
pub fn pick_non_bluetooth_source(sources: &[AudioSource]) -> Option<String> {
    sources
        .iter()
        .find(|s| s.name.starts_with("alsa_input.") && !s.monitor && !s.unusable)
        .map(|s| s.name.clone())
}

/// A `pactl` change, which prints nothing when it succeeds.
fn pactl_run(args: &[&str]) -> bool {
    let mut command = Command::new("pactl");
    command.args(args).env("LC_ALL", "C.UTF-8");
    bounded_bytes(command, Duration::from_secs(1), 4096, true).is_some()
}

fn pactl_output(args: &[&str]) -> Option<String> {
    let mut command = Command::new("pactl");
    // pactl translates values such as port availability; compare them in English.
    command.args(args).env("LC_ALL", "C.UTF-8");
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

/// X server time at which the current CLIPBOARD owner took the selection.
/// X11 only; `None` when the owner does not report one.
fn x11_clipboard_time() -> Option<u32> {
    if !command_exists("xclip") {
        return None;
    }
    let mut command = Command::new("xclip");
    command.args(["-o", "-selection", "clipboard", "-t", "TIMESTAMP"]);
    quick_output(command, Duration::from_millis(300))?
        .trim()
        .parse()
        .ok()
        .filter(|&time| time != 0)
}

/// Returns the X11 window ID owning CLIPBOARD (0 means confirmed empty), or
/// `None` if an X11 connection cannot be opened.
fn x11_clipboard_owner() -> Option<u32> {
    use x11rb::protocol::xproto::ConnectionExt as _;
    if !x_display_available() {
        return None;
    }
    let (connection, _) = x11rb::connect(None).ok()?;
    let atom = connection
        .intern_atom(true, b"CLIPBOARD")
        .ok()?
        .reply()
        .ok()?
        .atom;
    if atom == 0 {
        return Some(0);
    }
    Some(
        connection
            .get_selection_owner(atom)
            .ok()?
            .reply()
            .ok()?
            .owner,
    )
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
const MAX_FIELD_CAPTURE_BYTES: u64 = 256 * 1024;
const LARGE_PREFIX_BYTES: usize = 4096;

/// Error returned when the user's clipboard holds an unsupported, rich/file,
/// oversized, or unreadable format that cannot be safely snapshotted and restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardUnavailable;

impl std::fmt::Display for ClipboardUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "Clipboard holds rich, file, oversized, or unreadable data that cannot be restored automatically.",
        )
    }
}

impl std::error::Error for ClipboardUnavailable {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FieldRead {
    Empty,
    /// First prefix bytes of an oversized capture so restore can verify the
    /// clipboard still holds this capture rather than a newer user copy.
    TooLarge(Vec<u8>),
    Text(String),
}

fn read_x11_field_clipboard() -> FieldRead {
    let mut command = Command::new("xclip");
    command.args(["-o", "-selection", "clipboard"]);
    let Some(bytes) = bounded_bytes(
        command,
        Duration::from_millis(400),
        MAX_FIELD_CAPTURE_BYTES + 1,
        false,
    ) else {
        return FieldRead::Empty;
    };
    if bytes.len() as u64 > MAX_FIELD_CAPTURE_BYTES {
        let prefix = bytes[..bytes.len().min(LARGE_PREFIX_BYTES)].to_vec();
        return FieldRead::TooLarge(prefix);
    }
    if bytes.is_empty() {
        return FieldRead::Empty;
    }
    FieldRead::Text(String::from_utf8_lossy(&bytes).into_owned())
}

fn x11_clipboard_starts_with(prefix: &[u8]) -> bool {
    let mut command = Command::new("xclip");
    command.args(["-o", "-selection", "clipboard"]);
    bounded_bytes(
        command,
        Duration::from_millis(300),
        prefix.len() as u64,
        false,
    )
    .is_some_and(|bytes| bytes == prefix)
}

fn is_plain_text_target(target: &str) -> bool {
    matches!(
        target,
        "UTF8_STRING"
            | "STRING"
            | "TEXT"
            | "COMPOUND_TEXT"
            | "text/plain"
            | "text/plain;charset=utf-8"
            | "text/plain;charset=UTF-8"
            | "text/plain;charset=us-ascii"
    )
}

fn is_meta_target(target: &str) -> bool {
    matches!(
        target,
        "TARGETS" | "TIMESTAMP" | "MULTIPLE" | "SAVE_TARGETS" | "ATOMS"
    )
}

/// Classifies advertised MIME/X11 target names into plain-text-only, PNG-only,
/// or unsupported/rich (e.g. HTML, copied files, JPEG) so rich clipboards are
/// never silently downgraded to plain text.
fn classify_targets(targets: &str) -> TargetKind {
    let mut saw_text = false;
    let mut saw_png = false;
    let mut saw_other = false;
    for line in targets.lines() {
        let t = line.trim();
        if t.is_empty() || is_meta_target(t) {
            continue;
        }
        if is_plain_text_target(t) {
            saw_text = true;
        } else if t == "image/png" {
            saw_png = true;
        } else {
            saw_other = true;
        }
    }
    if saw_other || (saw_text && saw_png) {
        TargetKind::Unsupported
    } else if saw_text {
        TargetKind::PlainText
    } else if saw_png {
        TargetKind::Png
    } else {
        TargetKind::Unsupported
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    PlainText,
    Png,
    Unsupported,
}

/// A bounded snapshot of the user's clipboard for restore after whole-field
/// operations. Distinguishes confirmed empty clipboards from unsupported,
/// rich/file, oversized, or unreadable clipboards so destructive operations
/// never silently drop data that cannot be restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardSnapshot {
    Empty,
    Text(String),
    Binary { mime: &'static str, bytes: Vec<u8> },
    Unavailable,
}

pub fn snapshot_clipboard() -> ClipboardSnapshot {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    if session == "wayland" && command_exists("wl-paste") {
        let mut list = Command::new("wl-paste");
        list.arg("--list-types");
        let Some(types) = bounded_output(list, Duration::from_millis(300), 64 * 1024, true) else {
            return ClipboardSnapshot::Unavailable;
        };
        return match classify_targets(&types) {
            TargetKind::PlainText => {
                let mut cmd = Command::new("wl-paste");
                cmd.arg("--no-newline");
                match bounded_bytes(
                    cmd,
                    Duration::from_millis(400),
                    MAX_CLIPBOARD_SNAPSHOT_BYTES + 1,
                    true,
                ) {
                    Some(bytes) if bytes.len() as u64 > MAX_CLIPBOARD_SNAPSHOT_BYTES => {
                        ClipboardSnapshot::Unavailable
                    }
                    Some(bytes) if bytes.is_empty() => ClipboardSnapshot::Empty,
                    Some(bytes) => {
                        ClipboardSnapshot::Text(String::from_utf8_lossy(&bytes).into_owned())
                    }
                    None => ClipboardSnapshot::Unavailable,
                }
            }
            TargetKind::Png => {
                let mut cmd = Command::new("wl-paste");
                cmd.args(["--type", "image/png"]);
                match bounded_bytes(
                    cmd,
                    Duration::from_millis(600),
                    MAX_CLIPBOARD_SNAPSHOT_BYTES + 1,
                    true,
                ) {
                    Some(bytes)
                        if !bytes.is_empty()
                            && bytes.len() as u64 <= MAX_CLIPBOARD_SNAPSHOT_BYTES =>
                    {
                        ClipboardSnapshot::Binary {
                            mime: "image/png",
                            bytes,
                        }
                    }
                    _ => ClipboardSnapshot::Unavailable,
                }
            }
            TargetKind::Unsupported => ClipboardSnapshot::Unavailable,
        };
    }
    if (session == "x11" || x_display_available()) && command_exists("xclip") {
        if x11_clipboard_owner() == Some(0) {
            return ClipboardSnapshot::Empty;
        }
        let mut targets_cmd = Command::new("xclip");
        targets_cmd.args(["-o", "-selection", "clipboard", "-t", "TARGETS"]);
        let targets = bounded_output(targets_cmd, Duration::from_millis(300), 64 * 1024, true);
        let read_text = || {
            let mut cmd = Command::new("xclip");
            cmd.args(["-o", "-selection", "clipboard"]);
            match bounded_bytes(
                cmd,
                Duration::from_millis(400),
                MAX_CLIPBOARD_SNAPSHOT_BYTES + 1,
                true,
            ) {
                Some(bytes) if bytes.len() as u64 > MAX_CLIPBOARD_SNAPSHOT_BYTES => {
                    ClipboardSnapshot::Unavailable
                }
                Some(bytes) if bytes.is_empty() => ClipboardSnapshot::Empty,
                Some(bytes) => {
                    ClipboardSnapshot::Text(String::from_utf8_lossy(&bytes).into_owned())
                }
                None => ClipboardSnapshot::Unavailable,
            }
        };
        if let Some(targets) = targets {
            return match classify_targets(&targets) {
                TargetKind::PlainText => read_text(),
                TargetKind::Png => {
                    let mut cmd = Command::new("xclip");
                    cmd.args(["-o", "-selection", "clipboard", "-t", "image/png"]);
                    match bounded_bytes(
                        cmd,
                        Duration::from_millis(600),
                        MAX_CLIPBOARD_SNAPSHOT_BYTES + 1,
                        true,
                    ) {
                        Some(bytes)
                            if !bytes.is_empty()
                                && bytes.len() as u64 <= MAX_CLIPBOARD_SNAPSHOT_BYTES =>
                        {
                            ClipboardSnapshot::Binary {
                                mime: "image/png",
                                bytes,
                            }
                        }
                        _ => ClipboardSnapshot::Unavailable,
                    }
                }
                TargetKind::Unsupported => ClipboardSnapshot::Unavailable,
            };
        }
        // TARGETS failed: only treat as Empty if a plain read explicitly confirms
        // zero bytes; unreadable reads remain Unavailable so we never clear them.
        return read_text();
    }
    ClipboardSnapshot::Unavailable
}

pub fn restore_clipboard(snapshot: &ClipboardSnapshot) -> Result<()> {
    match snapshot {
        ClipboardSnapshot::Empty => clear_clipboard(),
        ClipboardSnapshot::Text(text) => copy_text(text),
        ClipboardSnapshot::Binary { mime, bytes } => copy_bytes(mime, bytes),
        ClipboardSnapshot::Unavailable => {
            bail!("cannot restore an unavailable clipboard snapshot")
        }
    }
}

fn clear_clipboard() -> Result<()> {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    if session == "wayland" && command_exists("wl-copy") {
        let status = Command::new("wl-copy")
            .arg("--clear")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            bail!("wl-copy --clear failed");
        }
        Ok(())
    } else if command_exists("xclip") {
        copy_with_args("xclip", &["-selection", "clipboard"], b"")
    } else {
        bail!("no supported clipboard command found")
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
    deliver(text, PasteTarget::CurrentFocus, || true, || true, false)
}

pub fn deliver_text_to(text: &str, target: Option<&FocusTarget>) -> Result<DeliveryOutcome> {
    deliver_text_to_checked(text, target, || true, false)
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

/// Whether the target is any recognised terminal emulator, including xterm-family
/// and other terminals that `is_terminal` leaves out for Ctrl+Shift+V pasting.
pub fn is_any_terminal(target: Option<&FocusTarget>) -> bool {
    if is_terminal(target) {
        return true;
    }
    target
        .and_then(|target| target.app_name.as_deref())
        .is_some_and(|app| {
            let normalized: String = app.chars().filter(|c| *c != ' ').collect();
            [
                "aterm",
                "contour",
                "coolretroterm",
                "eterm",
                "hyper",
                "mlterm",
                "rio",
                "roxterm",
                "rxvt",
                "st",
                "termite",
                "tilda",
                "urxvt",
                "uxterm",
                "xterm",
                "zutty",
            ]
            .iter()
            .any(|name| normalized.eq_ignore_ascii_case(name))
        })
}

/// Whether pasting can replace highlighted text in the target. No recognised
/// terminal can, including xterm and urxvt, which `is_terminal` leaves out.
pub fn replaces_selection(target: Option<&FocusTarget>) -> bool {
    !is_any_terminal(target)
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
/// `restore` puts the user's previous clipboard back after a paste.
pub fn deliver_text_to_checked(
    text: &str,
    target: Option<&FocusTarget>,
    is_current: impl Fn() -> bool,
    restore: bool,
) -> Result<DeliveryOutcome> {
    deliver_text_with_paste_check(text, target, is_current, || true, restore)
}

/// Revalidate the destination after copying and activating the window.
/// A failed check leaves the result on the clipboard for manual recovery.
pub fn deliver_text_with_paste_check(
    text: &str,
    target: Option<&FocusTarget>,
    is_current: impl Fn() -> bool,
    can_paste: impl FnOnce() -> bool,
    restore: bool,
) -> Result<DeliveryOutcome> {
    deliver(
        text,
        PasteTarget::Original(target),
        is_current,
        can_paste,
        restore,
    )
}

fn deliver(
    text: &str,
    destination: PasteTarget<'_>,
    is_current: impl Fn() -> bool,
    can_paste: impl FnOnce() -> bool,
    restore: bool,
) -> Result<DeliveryOutcome> {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let target = match destination {
        PasteTarget::Original(target) => target.filter(|t| x11_window_id(&t.window_id).is_some()),
        PasteTarget::CurrentFocus => None,
    };
    let x11 = session == "x11"
        && (target.is_some() || matches!(destination, PasteTarget::CurrentFocus))
        && command_exists("xdotool");
    // wtype, else the RemoteDesktop portal (which may first ask for consent).
    let wayland = session == "wayland";
    let terminal = is_terminal(target);
    // A trailing line break would press Enter in a shell and run the line.
    let text = if terminal {
        text.trim_end_matches(['\n', '\r'])
    } else {
        text
    };
    let keys = x11_paste_keys(terminal, text);
    // A restore still settling would race this copy or be snapshotted as the user's.
    let pending = PENDING_RESTORE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(pending) = pending {
        let _ = pending.join();
    }
    // Only a paste may take the clipboard back; a copy-only result must stay.
    let saved = if restore && ((x11 && keys.is_some()) || wayland) {
        snapshot_clipboard_for_restore()
    } else {
        ClipboardSnapshot::Unavailable
    };
    let copied_at = std::cell::Cell::new(None);
    let outcome = deliver_with_steps(
        text,
        // A copy-only result leaves focus where the user put it.
        if x11 && keys.is_some() { target } else { None },
        is_current,
        |text| {
            copy_text(text)?;
            if x11 && saved != ClipboardSnapshot::Unavailable {
                copied_at.set(x11_clipboard_time());
            }
            Ok(())
        },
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
                // wtype exits non-zero at once where the compositor lacks a virtual keyboard.
                let typed = command_exists("wtype")
                    && Command::new("wtype")
                        .args(["-M", "ctrl", "v", "-m", "ctrl"])
                        .status()?
                        .success();
                Ok(typed || portal::paste())
            } else {
                Ok(false)
            }
        },
    )?;
    if outcome == DeliveryOutcome::Attempted && saved != ClipboardSnapshot::Unavailable {
        // Off the delivery path, so the session finishes and a new take can start.
        let text = text.to_owned();
        let copied_at = copied_at.get();
        let mut pending = PENDING_RESTORE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *pending = Some(thread::spawn(move || {
            restore_after_paste(
                &text,
                outcome,
                &saved,
                // Long enough for a busy app to read the transcript it was pasted.
                || thread::sleep(Duration::from_secs(1)),
                // A newer X11 owner, even of the same text, is the user's copy.
                // shortcut: Wayland has no owner time; a same-text copy there is overwritten.
                |text| {
                    // Without a readable X11 owner time, ownership is unknown: keep it.
                    (!x11 || (copied_at.is_some() && x11_clipboard_time() == copied_at))
                        && clipboard_holds_text(text)
                },
                restore_clipboard,
            )
        }));
    }
    Ok(outcome)
}

/// A web-page style copy: HTML plus plain text, and no files or images.
fn html_with_text(targets: &str) -> bool {
    let targets: Vec<&str> = targets.lines().map(str::trim).collect();
    targets.contains(&"text/html")
        && targets.iter().any(|t| is_plain_text_target(t))
        && !targets
            .iter()
            .any(|t| *t == "text/uri-list" || t.contains("copied-files") || t.starts_with("image/"))
}

/// The last automatic paste's clipboard restore, while it settles.
static PENDING_RESTORE: std::sync::Mutex<Option<thread::JoinHandle<()>>> =
    std::sync::Mutex::new(None);

/// Like `snapshot_clipboard`, but formatted (HTML) text keeps its plain
/// text: after a paste, losing formatting beats losing the copy. Files and
/// other formats stay unrestorable.
fn snapshot_clipboard_for_restore() -> ClipboardSnapshot {
    let snapshot = snapshot_clipboard();
    if snapshot != ClipboardSnapshot::Unavailable {
        return snapshot;
    }
    let wayland = env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland");
    let mut list = Command::new(if wayland { "wl-paste" } else { "xclip" });
    if wayland {
        list.arg("--list-types");
    } else {
        list.args(["-o", "-selection", "clipboard", "-t", "TARGETS"]);
    }
    let targets = bounded_output(list, Duration::from_millis(300), 64 * 1024, true);
    if !targets.is_some_and(|targets| html_with_text(&targets)) {
        return ClipboardSnapshot::Unavailable;
    }
    let command = if wayland {
        let mut command = Command::new("wl-paste");
        command.args(["--no-newline", "--type", "text"]);
        command
    } else {
        let mut command = Command::new("xclip");
        command.args(["-o", "-selection", "clipboard", "-t", "UTF8_STRING"]);
        command
    };
    match bounded_bytes(
        command,
        Duration::from_millis(400),
        MAX_CLIPBOARD_SNAPSHOT_BYTES + 1,
        true,
    ) {
        Some(bytes) if !bytes.is_empty() && bytes.len() as u64 <= MAX_CLIPBOARD_SNAPSHOT_BYTES => {
            String::from_utf8(bytes).map_or(ClipboardSnapshot::Unavailable, ClipboardSnapshot::Text)
        }
        _ => ClipboardSnapshot::Unavailable,
    }
}

/// Put the user's clipboard back after an automatic paste, unless something
/// newer replaced the transcript meanwhile. Best effort: never fails delivery.
fn restore_after_paste(
    text: &str,
    outcome: DeliveryOutcome,
    saved: &ClipboardSnapshot,
    settle: impl FnOnce(),
    clipboard_holds: impl FnOnce(&str) -> bool,
    restore: impl FnOnce(&ClipboardSnapshot) -> Result<()>,
) {
    if outcome != DeliveryOutcome::Attempted || *saved == ClipboardSnapshot::Unavailable {
        return;
    }
    settle();
    if clipboard_holds(text)
        && let Err(error) = restore(saved)
    {
        eprintln!("Mumbl could not restore the clipboard: {error:#}");
    }
}

/// Whether a helper exited successfully within `timeout`; a slow one is killed.
pub fn bounded_status(mut command: Command, timeout: Duration) -> Result<bool> {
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
            // A process stuck in the kernel (a wedged driver) ignores SIGKILL
            // until it returns, so reap it off the caller's thread.
            thread::spawn(move || child.wait());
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

fn send_x11_key_chord(key: &str) -> Result<bool> {
    Ok(Command::new("xdotool")
        .args(["key", "--clearmodifiers", &format!("ctrl+{key}")])
        .status()?
        .success())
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

/// Validates that `target` is an identifiable, non-terminal X11 window before
/// Mumbl sends destructive whole-field chords (Ctrl+A / Ctrl+C / Ctrl+V).
pub fn verify_field_target(target: Option<&FocusTarget>) -> Result<&FocusTarget> {
    let Some(target) = target else {
        bail!("Whole-field transform requires X11 with an identifiable non-terminal window.");
    };
    if !replaces_selection(Some(target)) {
        bail!("Whole-field transform is unavailable in terminals.");
    }
    if x11_window_id(&target.window_id).is_none() {
        bail!("Cannot identify the focused window.");
    }
    if target.app_name.is_none() {
        bail!("Cannot verify that the focused window is not a terminal.");
    }
    Ok(target)
}

/// Whether `target` is still the active X11 window.
pub fn is_window_active(target: &FocusTarget) -> bool {
    env::var("XDG_SESSION_TYPE").ok().as_deref() == Some("x11")
        && command_exists("xdotool")
        && x11_window_id(&target.window_id).is_some()
        && x11_window_is_active(target)
}

/// Captures the full contents of the focused text field using Ctrl+A / Ctrl+C
/// and restores the user's prior clipboard immediately afterward. Refuses
/// Wayland (where focused app identity cannot be verified), terminals (where
/// Ctrl+C sends SIGINT), and unknown X11 targets.
pub fn capture_focused_field(
    target: Option<&FocusTarget>,
    is_current: impl Fn() -> bool,
) -> Result<String> {
    let valid_target = verify_field_target(target)?;
    if env::var("XDG_SESSION_TYPE").ok().as_deref() != Some("x11") {
        bail!("Whole-field transform requires an X11 session.");
    }
    if !command_exists("xclip") || !command_exists("xdotool") {
        bail!("Whole-field transform on X11 requires xclip and xdotool.");
    }
    let nonce = PROBE_NONCE.fetch_add(1, Ordering::Relaxed);
    let sentinel = format!("__mumbl_field_probe_{}_{nonce}__", std::process::id());
    capture_field_with_steps(
        &sentinel,
        valid_target,
        is_current,
        snapshot_clipboard,
        copy_text,
        restore_clipboard,
        activate_x11_window,
        x11_window_is_active,
        || send_x11_key_chord("a"),
        || thread::sleep(Duration::from_millis(40)),
        || send_x11_key_chord("c"),
        read_x11_field_clipboard,
        x11_clipboard_holds,
        x11_clipboard_starts_with,
        x11_clipboard_time,
        || thread::sleep(Duration::from_millis(25)),
        16,
    )
}

#[allow(clippy::too_many_arguments)]
fn capture_field_with_steps(
    sentinel: &str,
    target: &FocusTarget,
    is_current: impl Fn() -> bool,
    snapshot: impl FnOnce() -> ClipboardSnapshot,
    copy: impl FnOnce(&str) -> Result<()>,
    restore: impl FnOnce(&ClipboardSnapshot) -> Result<()>,
    activate: impl FnOnce(&FocusTarget) -> Result<bool>,
    verify_focus: impl Fn(&FocusTarget) -> bool,
    select_all: impl FnOnce() -> Result<bool>,
    pause_between_keys: impl FnOnce(),
    copy_selection: impl FnOnce() -> Result<bool>,
    mut read_clipboard: impl FnMut() -> FieldRead,
    clipboard_holds: impl Fn(&str) -> bool,
    clipboard_starts_with: impl Fn(&[u8]) -> bool,
    mut read_timestamp: impl FnMut() -> Option<u32>,
    mut poll_wait: impl FnMut(),
    max_polls: usize,
) -> Result<String> {
    if !is_current() {
        bail!("Transform cancelled.");
    }
    let saved = snapshot();
    if saved == ClipboardSnapshot::Unavailable {
        return Err(ClipboardUnavailable.into());
    }
    copy(sentinel)?;
    let sentinel_ts = read_timestamp();
    let mut restore_slot = Some(restore);
    let mut restore_matching = |expected: &str,
                                expected_ts: Option<u32>,
                                read_ts: &mut dyn FnMut() -> Option<u32>|
     -> Result<()> {
        let ts_matches = expected_ts.is_none() || read_ts() == expected_ts;
        if ts_matches
            && clipboard_holds(expected)
            && let Some(restore_fn) = restore_slot.take()
        {
            return restore_fn(&saved);
        }
        Ok(())
    };
    match activate(target) {
        Ok(true) => {}
        Ok(false) => {
            let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
            bail!("Focused window could not be activated.");
        }
        Err(error) => {
            let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
            return Err(error);
        }
    }
    if !verify_focus(target) {
        let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
        bail!("Focused window changed.");
    }
    if !is_current() {
        let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
        bail!("Transform cancelled.");
    }
    match select_all() {
        Ok(true) => {}
        Ok(false) => {
            let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
            bail!("Could not select the focused field.");
        }
        Err(error) => {
            let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
            return Err(error);
        }
    }
    pause_between_keys();
    // Recheck focus and cancellation right before Ctrl+C so focus switching
    // during the 40 ms pause never sends Ctrl+C to another window.
    if !is_current() {
        let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
        bail!("Transform cancelled.");
    }
    if !verify_focus(target) {
        let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
        bail!("Focused window changed.");
    }
    match copy_selection() {
        Ok(true) => {}
        Ok(false) => {
            let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
            bail!("Could not copy the focused field.");
        }
        Err(error) => {
            let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
            return Err(error);
        }
    }
    let mut captured = None;
    let mut too_large = None;
    for attempt in 0..max_polls {
        if !is_current() {
            // If Ctrl+C already replaced the sentinel before cancellation, try
            // restoring when the current capture still owns the clipboard.
            match read_clipboard() {
                FieldRead::Text(text) if text != sentinel => {
                    let ts = read_timestamp();
                    let _ = restore_matching(&text, ts, &mut read_timestamp);
                }
                _ => {
                    let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
                }
            }
            bail!("Transform cancelled.");
        }
        match read_clipboard() {
            FieldRead::TooLarge(prefix) => {
                too_large = Some((prefix, read_timestamp()));
                break;
            }
            FieldRead::Text(text) if text != sentinel => {
                captured = Some((text, read_timestamp()));
                break;
            }
            FieldRead::Text(_) | FieldRead::Empty => {}
        }
        if attempt + 1 < max_polls {
            poll_wait();
        }
    }
    if let Some((prefix, large_ts)) = too_large {
        // Require positive prefix evidence (and matching timestamp when
        // available) before restoring over an oversized capture.
        let ts_matches = large_ts.is_none() || read_timestamp() == large_ts;
        if ts_matches
            && clipboard_starts_with(&prefix)
            && let Some(restore_fn) = restore_slot.take()
        {
            let _ = restore_fn(&saved);
        }
        bail!("Field text is too long.");
    }
    let Some((text, captured_ts)) = captured else {
        let _ = restore_matching(sentinel, sentinel_ts, &mut read_timestamp);
        bail!("Focused field is empty or could not be copied.");
    };
    restore_matching(&text, captured_ts, &mut read_timestamp)
        .context("restore clipboard after capturing field")?;
    if text.trim().is_empty() {
        bail!("Focused field is empty.");
    }
    Ok(text)
}

/// Replaces the entire focused text field using Ctrl+A / Ctrl+V and restores
/// the user's clipboard after a settle period when automatic paste succeeds.
/// Refuses unverified targets, Wayland sessions without app identity, and
/// terminals. Leaves `text` on the clipboard when manual paste is required.
/// Returns `(outcome, restore_failed)` so callers know when pasting succeeded
/// even if restoring the previous clipboard failed.
pub fn replace_focused_field(
    text: &str,
    target: Option<&FocusTarget>,
    is_current: impl Fn() -> bool,
    can_paste: impl Fn() -> bool,
) -> Result<(DeliveryOutcome, bool)> {
    let Ok(valid_target) = verify_field_target(target) else {
        copy_text(text)?;
        return Ok((DeliveryOutcome::ManualRequired, false));
    };
    if env::var("XDG_SESSION_TYPE").ok().as_deref() != Some("x11")
        || !command_exists("xclip")
        || !command_exists("xdotool")
    {
        copy_text(text)?;
        return Ok((DeliveryOutcome::ManualRequired, false));
    }
    replace_field_with_steps(
        text,
        valid_target,
        is_current,
        snapshot_clipboard,
        copy_text,
        restore_clipboard,
        || thread::sleep(Duration::from_millis(80)),
        activate_x11_window,
        |target| can_paste() && x11_window_is_active(target),
        x11_clipboard_holds,
        || send_x11_key_chord("a"),
        || thread::sleep(Duration::from_millis(40)),
        || send_x11_key_chord("v"),
        || thread::sleep(Duration::from_millis(500)),
        clipboard_holds_text,
        x11_clipboard_time,
    )
}

#[allow(clippy::too_many_arguments)]
fn replace_field_with_steps(
    text: &str,
    target: &FocusTarget,
    is_current: impl Fn() -> bool,
    snapshot: impl FnOnce() -> ClipboardSnapshot,
    copy: impl FnOnce(&str) -> Result<()>,
    restore: impl FnOnce(&ClipboardSnapshot) -> Result<()>,
    settle_copy: impl FnOnce(),
    activate: impl FnOnce(&FocusTarget) -> Result<bool>,
    verify_destination: impl Fn(&FocusTarget) -> bool,
    clipboard_holds_before_paste: impl Fn(&str) -> bool,
    select_all: impl FnOnce() -> Result<bool>,
    pause_between_keys: impl FnOnce(),
    paste: impl FnOnce() -> Result<bool>,
    settle_paste: impl FnOnce(),
    clipboard_holds_after_paste: impl Fn(&str) -> bool,
    mut read_timestamp: impl FnMut() -> Option<u32>,
) -> Result<(DeliveryOutcome, bool)> {
    if !is_current() {
        return Ok((DeliveryOutcome::Cancelled, false));
    }
    let saved = snapshot();
    if saved == ClipboardSnapshot::Unavailable {
        return Err(ClipboardUnavailable.into());
    }
    copy(text)?;
    let copied_ts = read_timestamp();
    settle_copy();
    let mut restore_slot = Some(restore);
    let mut restore_if_still = |read_ts: &mut dyn FnMut() -> Option<u32>| -> bool {
        let ts_matches = copied_ts.is_none() || read_ts() == copied_ts;
        if ts_matches
            && clipboard_holds_after_paste(text)
            && let Some(restore_fn) = restore_slot.take()
        {
            return restore_fn(&saved).is_err();
        }
        false
    };
    if !is_current() {
        let restore_failed = restore_if_still(&mut read_timestamp);
        return Ok((DeliveryOutcome::Cancelled, restore_failed));
    }
    let mut manual = |known_changed: bool, read_ts: &mut dyn FnMut() -> Option<u32>| {
        if !is_current() {
            let restore_failed = restore_if_still(read_ts);
            Ok((DeliveryOutcome::Cancelled, restore_failed))
        } else if known_changed || !clipboard_holds_before_paste(text) {
            Ok((DeliveryOutcome::ClipboardChanged, false))
        } else {
            Ok((DeliveryOutcome::ManualRequired, false))
        }
    };
    if !activate(target)? {
        return manual(false, &mut read_timestamp);
    }
    if !clipboard_holds_before_paste(text) {
        return manual(true, &mut read_timestamp);
    }
    if !verify_destination(target) {
        return manual(false, &mut read_timestamp);
    }
    if !is_current() {
        let restore_failed = restore_if_still(&mut read_timestamp);
        return Ok((DeliveryOutcome::Cancelled, restore_failed));
    }
    if !select_all()? {
        return Ok((DeliveryOutcome::ManualRequired, false));
    }
    pause_between_keys();
    // Recheck cancellation, clipboard ownership, AND destination focus right
    // before Ctrl+V so focus switching or user input during the 40 ms pause
    // never pastes into the wrong window or field.
    if !is_current() {
        let restore_failed = restore_if_still(&mut read_timestamp);
        return Ok((DeliveryOutcome::Cancelled, restore_failed));
    }
    if !clipboard_holds_before_paste(text) {
        return Ok((DeliveryOutcome::ClipboardChanged, false));
    }
    if !verify_destination(target) {
        return Ok((DeliveryOutcome::ManualRequired, false));
    }
    if paste()? {
        settle_paste();
        let restore_failed = restore_if_still(&mut read_timestamp);
        Ok((DeliveryOutcome::Attempted, restore_failed))
    } else {
        Ok((DeliveryOutcome::ManualRequired, false))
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

/// Moves the overlay to the bottom or top centre of `monitor`.
pub fn position_overlay(monitor: MonitorRect, top: bool) {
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
            let (x, y) = overlay_origin(monitor, window, top);
            let _ = Command::new("xdotool")
                .args(["windowmove", window_id, &x.to_string(), &y.to_string()])
                .status();
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn overlay_origin(monitor: MonitorRect, window: MonitorRect, top: bool) -> (i32, i32) {
    let x = monitor.x + (monitor.width - window.width) / 2;
    // The pill is drawn in the bottom of the window, with the hover toolbar
    // above it, so a top window sits just under the edge.
    let y = if top {
        monitor.y + 8
    } else {
        monitor.y + monitor.height - window.height - 48
    };
    (x, y)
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

    #[test]
    fn wayland_paste_uses_the_portal_where_wtype_cannot_work() {
        let all = |_: &str| true;
        let no_wtype = |name: &str| name != "wtype";
        let pick = |session, desktop, has: &dyn Fn(&str) -> bool, portal| {
            automatic_delivery(session, desktop, has, || portal)
        };
        assert_eq!(
            pick("x11", "GNOME", &all, true).as_deref(),
            Some("x11-clipboard-paste")
        );
        // Sway and other wlroots compositors keep wtype even with a portal.
        assert_eq!(
            pick("wayland", "sway", &all, true).as_deref(),
            Some("wayland-clipboard-paste")
        );
        assert_eq!(
            pick("wayland", "ubuntu:GNOME", &all, true).as_deref(),
            Some("wayland-portal-paste")
        );
        assert_eq!(
            pick("wayland", "KDE", &all, true).as_deref(),
            Some("wayland-portal-paste")
        );
        assert_eq!(
            pick("wayland", "sway", &no_wtype, true).as_deref(),
            Some("wayland-portal-paste")
        );
        // Without a portal keyboard, wtype is still reported as before (#82).
        assert_eq!(
            pick("wayland", "GNOME", &all, false).as_deref(),
            Some("wayland-clipboard-paste")
        );
        assert_eq!(pick("wayland", "GNOME", &no_wtype, false), None);
        assert_eq!(
            pick("wayland", "GNOME", &|n: &str| n != "wl-copy", true),
            None
        );
    }
    use std::{
        cell::{Cell, RefCell},
        fs,
        os::unix::fs::PermissionsExt,
    };

    #[test]
    fn reads_raw_channel_volumes_from_pactl() {
        let stereo = "Volume: front-left: 65536 / 100% / 0.00 dB,   front-right: 32768 /  50% / -18.06 dB\n        balance -1.00\n";
        assert_eq!(parse_sink_volumes(stereo), Some(vec![65536, 32768]));
        let mono = "Volume: mono: 19661 /  30% / -31.37 dB\n";
        assert_eq!(parse_sink_volumes(mono), Some(vec![19661]));
        assert_eq!(parse_sink_volumes("Failure: No such entity\n"), None);
        assert_eq!(parse_sink_volumes("Volume: front-left: n/a\n"), None);
    }

    #[test]
    fn reads_player_names_and_status_from_dbus_send() {
        let names = "method return time=1.0 sender=org.freedesktop.DBus -> destination=:1.9 serial=3 reply_serial=2\n   array [\n      string \"org.freedesktop.DBus\"\n      string \":1.107\"\n      string \"org.mpris.MediaPlayer2.firefox.instance_1_23\"\n   ]\n";
        assert_eq!(
            parse_dbus_strings(names),
            [
                "org.freedesktop.DBus",
                ":1.107",
                "org.mpris.MediaPlayer2.firefox.instance_1_23"
            ]
        );
        let status = "method return time=1.0 sender=:1.50 -> destination=:1.9 serial=7 reply_serial=2\n   variant       string \"Playing\"\n";
        assert_eq!(parse_dbus_strings(status), ["Playing"]);
        assert!(
            parse_dbus_strings("Error org.freedesktop.DBus.Error.ServiceUnknown: gone\n")
                .is_empty()
        );
    }

    #[test]
    fn tells_headphones_from_speakers_in_pactl_json() {
        let sinks = r#"[
            {"name":"alsa_output.pci.analog-stereo","active_port":"analog-output-headphones",
             "properties":{},"ports":[{"name":"analog-output-speaker","type":"Speaker"},
                                      {"name":"analog-output-headphones","type":"Headphones"}]},
            {"name":"alsa_output.laptop","active_port":"analog-output-speaker","properties":{},
             "ports":[{"name":"analog-output-speaker","type":"Speaker"},
                      {"name":"analog-output-headphones","type":"Headphones"}]},
            {"name":"alsa_output.old-pactl","active_port":"[Out] Headphones",
             "properties":{},"ports":[{"name":"[Out] Headphones"}]},
            {"name":"alsa_output.typed","active_port":"port-2","properties":{},
             "ports":[{"name":"port-2","type":"Headset"}]},
            {"name":"bluez_output.00_1B_66.1","active_port":"output",
             "properties":{"device.form_factor":"headphone"},
             "ports":[{"name":"output","type":"Unknown"}]},
            {"name":"bluez_output.speaker.1","active_port":"speaker-output",
             "properties":{"device.form_factor":"speaker"},
             "ports":[{"name":"speaker-output","type":"Speaker"}]},
            {"name":"usb-headset.speaker","active_port":"analog-output-speaker",
             "properties":{"device.form_factor":"headset"},
             "ports":[{"name":"analog-output-speaker","type":"Speaker"}]},
            {"name":"alsa_output.hdmi","active_port":"hdmi-output-0","properties":{},
             "ports":[{"name":"hdmi-output-0","type":"HDMI"}]}]"#;
        let headphones = |name| parse_headphone_sink(sinks, name);
        assert!(headphones("alsa_output.pci.analog-stereo"));
        assert!(!headphones("alsa_output.laptop"));
        assert!(headphones("alsa_output.old-pactl"));
        assert!(headphones("alsa_output.typed"));
        assert!(headphones("bluez_output.00_1B_66.1"));
        assert!(!headphones("bluez_output.speaker.1"));
        assert!(!headphones("alsa_output.hdmi"));
        assert!(!headphones("usb-headset.speaker"));
        assert!(!headphones("gone"));
        assert!(!parse_headphone_sink(
            "Failed to connect",
            "alsa_output.laptop"
        ));
    }

    #[test]
    fn reads_mute_and_the_active_port_from_pactl_json() {
        let sources = parse_sources_json(
            r#"[{"index":1,"name":"alsa_input.pci.analog-stereo","description":"Built-in",
                 "mute":false,"active_port":"analog-input-mic","properties":{},
                 "ports":[{"name":"analog-input-internal","availability":"available"},
                          {"name":"analog-input-mic","availability":"not available"}]},
                {"index":2,"name":"alsa_input.usb-mic.mono-fallback","description":"USB",
                 "mute":true,"active_port":"analog-input-mic","properties":{},
                 "ports":[{"name":"analog-input-mic","availability":"availability unknown"}]},
                {"index":3,"name":"alsa_input.usb-cam.mono-fallback","description":"Webcam",
                 "mute":false,"active_port":"analog-input-mic","properties":{},
                 "ports":[{"name":"analog-input-mic","availability":"availability unknown"}]},
                {"index":4,"name":"alsa_output.hdmi.monitor","description":"Monitor",
                 "mute":false,"active_port":null,"properties":{"device.class":"monitor"},
                 "ports":[]}]"#,
        )
        .unwrap();
        let flags: Vec<_> = sources.iter().map(|s| (s.unusable, s.monitor)).collect();
        assert_eq!(
            flags,
            [(true, false), (true, false), (false, false), (false, true)]
        );
        assert_eq!(
            pick_non_bluetooth_source(&sources).as_deref(),
            Some("alsa_input.usb-cam.mono-fallback")
        );
        assert!(parse_sources_json("Failed to connect").is_none());
    }

    #[test]
    fn a_bluetooth_default_falls_back_to_a_wired_microphone_only() {
        let source = |name: &str, monitor| AudioSource {
            id: String::new(),
            name: name.into(),
            description: String::new(),
            monitor,
            unusable: false,
        };
        let headset = source("bluez_input.00:1B:66:AA:BB:CC.0", false);
        assert!(is_bluetooth_source(&headset.name));
        assert!(is_bluetooth_source(
            "bluez_source.00_1B_66.handsfree_head_unit"
        ));
        assert!(!is_bluetooth_source(
            "alsa_input.pci-0000_00_1f.3.analog-stereo"
        ));
        let empty_jack = AudioSource {
            unusable: true,
            ..source("alsa_input.pci-0000_00_1f.3.analog-stereo", false)
        };
        let sources = [
            headset.clone(),
            source("bluez_output.00_1B_66.1.monitor", true),
            source("alsa_output.pci-0000_00_1f.3.analog-stereo.monitor", true),
            source("rnnoise_source", false),
            empty_jack,
            source(
                "alsa_input.usb-0c76_JOUNIVO_MICROPHONE-00.mono-fallback",
                false,
            ),
        ];
        assert_eq!(
            pick_non_bluetooth_source(&sources).as_deref(),
            Some("alsa_input.usb-0c76_JOUNIVO_MICROPHONE-00.mono-fallback")
        );
        // The headset is the only working microphone: keep it.
        assert_eq!(pick_non_bluetooth_source(&sources[..5]), None);
    }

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
    fn overlay_sits_at_the_bottom_or_top_centre_of_its_monitor() {
        let monitor = MonitorRect {
            x: 1920,
            y: 100,
            width: 2560,
            height: 1440,
        };
        let window = MonitorRect {
            x: 0,
            y: 0,
            width: 196,
            height: 94,
        };
        assert_eq!(overlay_origin(monitor, window, false), (3102, 1398));
        assert_eq!(overlay_origin(monitor, window, true), (3102, 108));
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
            deliver_text_to_checked("private text", None, || false, false).unwrap(),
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
    fn only_formatted_text_falls_back_to_plain_text() {
        assert!(html_with_text(
            "TARGETS\ntext/html\nUTF8_STRING\ntext/plain"
        ));
        assert!(!html_with_text(
            "x-special/gnome-copied-files\ntext/uri-list\nUTF8_STRING"
        ));
        assert!(!html_with_text("text/html\nUTF8_STRING\nimage/png"));
        assert!(!html_with_text("text/html"));
    }

    #[test]
    fn automatic_paste_restores_the_previous_clipboard() {
        let saved = ClipboardSnapshot::Text("user clip".into());
        let run = |outcome, saved: &ClipboardSnapshot, changed: bool| {
            let clipboard = RefCell::new("Dictated.".to_owned());
            restore_after_paste(
                "Dictated.",
                outcome,
                saved,
                || {
                    if changed {
                        *clipboard.borrow_mut() = "newer copy".into();
                    }
                },
                |text| *clipboard.borrow() == text,
                |snapshot| {
                    let ClipboardSnapshot::Text(text) = snapshot else {
                        bail!("unexpected snapshot")
                    };
                    *clipboard.borrow_mut() = text.clone();
                    Ok(())
                },
            );
            clipboard.into_inner()
        };
        assert_eq!(run(DeliveryOutcome::Attempted, &saved, false), "user clip");
        // A manual paste needs the transcript; a newer copy is the user's.
        assert_eq!(
            run(DeliveryOutcome::ManualRequired, &saved, false),
            "Dictated."
        );
        assert_eq!(run(DeliveryOutcome::Attempted, &saved, true), "newer copy");
        // Nothing restorable (or restore turned off) leaves the transcript.
        let none = ClipboardSnapshot::Unavailable;
        assert_eq!(run(DeliveryOutcome::Attempted, &none, false), "Dictated.");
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
    fn x11_paste_without_a_known_target_only_copies() {
        const CHILD_DIR: &str = "MUMBL_X11_TARGET_TEST_DIR";
        let Some(dir) = env::var_os(CHILD_DIR).map(PathBuf::from) else {
            // Fake X11 helpers on an isolated PATH, in a child so the env stays local.
            let dir = tempfile::tempdir().unwrap();
            let fake = |name: &str, body: &str| {
                let path = dir.path().join(name);
                fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            };
            // Shell builtins only: PATH holds nothing but these fakes.
            fake(
                "xclip",
                &format!(
                    "cd '{}'\n[ \"$1\" = -o ] && {{ read -r c < clip; printf %s \"$c\"; exit; }}\n\
                     read -r c; echo \"$c\" > clip",
                    dir.path().display()
                ),
            );
            fake(
                "xdotool",
                &format!(
                    "cd '{}'\necho \"$*\" >> log\n[ \"$1\" = getactivewindow ] || exit 0\n\
                     read -r active < active\n\
                     case $active in fail) exit 1 ;; empty) ;; *) echo \"$active\" ;; esac",
                    dir.path().display()
                ),
            );
            let output = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::x11_paste_without_a_known_target_only_copies",
                ])
                .env(CHILD_DIR, dir.path())
                .env("PATH", dir.path())
                .env("XDG_SESSION_TYPE", "x11")
                .env_remove("DISPLAY")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let run = |active: &str, deliver: &dyn Fn() -> Result<DeliveryOutcome>| {
            fs::write(dir.join("active"), active).unwrap();
            let _ = fs::remove_file(dir.join("log"));
            let outcome = deliver().unwrap();
            let log = fs::read_to_string(dir.join("log")).unwrap_or_default();
            (outcome, log.lines().any(|line| line.starts_with("key ")))
        };
        let automatic =
            || deliver_text_to_checked("text", focused_window().as_ref(), || true, false);
        // A failed or empty window lookup copies only.
        assert_eq!(
            run("fail", &automatic),
            (DeliveryOutcome::ManualRequired, false)
        );
        assert_eq!(
            run("empty", &automatic),
            (DeliveryOutcome::ManualRequired, false)
        );
        assert_eq!(run("42", &automatic), (DeliveryOutcome::Attempted, true));
        // mumblctl test-insert pastes into whatever the user focused.
        assert_eq!(
            run("fail", &|| deliver_text("text")),
            (DeliveryOutcome::Attempted, true)
        );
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
        let apply_restore = |clipboard: &RefCell<String>, snap: &ClipboardSnapshot| -> Result<()> {
            match snap {
                ClipboardSnapshot::Empty => clipboard.borrow_mut().clear(),
                ClipboardSnapshot::Text(t) => *clipboard.borrow_mut() = t.clone(),
                ClipboardSnapshot::Binary { .. } => {}
                ClipboardSnapshot::Unavailable => bail!("unavailable"),
            }
            Ok(())
        };

        // Happy path: sentinel replaced by field text, then original clipboard restored.
        let clipboard = RefCell::new("original clip".to_owned());
        let captured = capture_field_with_steps(
            "__sentinel__",
            &target,
            || true,
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| apply_restore(&clipboard, snap),
            |_| Ok(true),
            |_| true,
            || Ok(true),
            || {},
            || {
                *clipboard.borrow_mut() = "field draft".into();
                Ok(true)
            },
            || FieldRead::Text(clipboard.borrow().clone()),
            |expected| *clipboard.borrow() == expected,
            |prefix| clipboard.borrow().as_bytes().starts_with(prefix),
            || Some(10),
            || {},
            4,
        )
        .unwrap();
        assert_eq!(captured, "field draft");
        assert_eq!(*clipboard.borrow(), "original clip");

        // Empty original clipboard + empty field clears probe sentinel instead of leaving it behind.
        let clipboard = RefCell::new(String::new());
        let err = capture_field_with_steps(
            "__sentinel__",
            &target,
            || true,
            || ClipboardSnapshot::Empty,
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| apply_restore(&clipboard, snap),
            |_| Ok(true),
            |_| true,
            || Ok(true),
            || {},
            || Ok(true),
            || FieldRead::Text(clipboard.borrow().clone()),
            |expected| *clipboard.borrow() == expected,
            |prefix| clipboard.borrow().as_bytes().starts_with(prefix),
            || Some(10),
            || {},
            2,
        )
        .unwrap_err();
        assert!(err.to_string().contains("empty"), "{err}");
        assert_eq!(*clipboard.borrow(), "");

        // Unavailable snapshot aborts before modifying the clipboard.
        let clipboard = RefCell::new("binary-jpeg".to_owned());
        let err = capture_field_with_steps(
            "__sentinel__",
            &target,
            || true,
            || ClipboardSnapshot::Unavailable,
            |_| panic!("must not overwrite an unavailable clipboard"),
            |_| Ok(()),
            |_| Ok(true),
            |_| true,
            || Ok(true),
            || {},
            || Ok(true),
            || FieldRead::Empty,
            |_| true,
            |_| true,
            || None,
            || {},
            2,
        )
        .unwrap_err();
        assert!(err.is::<ClipboardUnavailable>(), "{err}");
        assert_eq!(*clipboard.borrow(), "binary-jpeg");

        // Helper error from activate still restores clipboard.
        let clipboard = RefCell::new("keep me".to_owned());
        assert!(
            capture_field_with_steps(
                "__sentinel__",
                &target,
                || true,
                || ClipboardSnapshot::Text(clipboard.borrow().clone()),
                |text| {
                    *clipboard.borrow_mut() = text.to_owned();
                    Ok(())
                },
                |snap| apply_restore(&clipboard, snap),
                |_| bail!("xdotool failed"),
                |_| true,
                || Ok(true),
                || {},
                || Ok(true),
                || FieldRead::Empty,
                |expected| *clipboard.borrow() == expected,
                |_| true,
                || Some(10),
                || {},
                2,
            )
            .is_err()
        );
        assert_eq!(*clipboard.borrow(), "keep me");

        // Focus lost during the 40 ms pause between Ctrl+A and Ctrl+C stops before Ctrl+C.
        let clipboard = RefCell::new("keep me".to_owned());
        let focus_ok = Cell::new(true);
        assert!(
            capture_field_with_steps(
                "__sentinel__",
                &target,
                || true,
                || ClipboardSnapshot::Text(clipboard.borrow().clone()),
                |text| {
                    *clipboard.borrow_mut() = text.to_owned();
                    Ok(())
                },
                |snap| apply_restore(&clipboard, snap),
                |_| Ok(true),
                |_| focus_ok.get(),
                || Ok(true),
                || focus_ok.set(false),
                || panic!("never send Ctrl+C after focus switched"),
                || FieldRead::Empty,
                |expected| *clipboard.borrow() == expected,
                |_| true,
                || Some(10),
                || {},
                2,
            )
            .is_err()
        );
        assert_eq!(*clipboard.borrow(), "keep me");

        // Oversized field restores saved clipboard only when clipboard still matches its prefix.
        let clipboard = RefCell::new("keep me".to_owned());
        let err = capture_field_with_steps(
            "__sentinel__",
            &target,
            || true,
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| apply_restore(&clipboard, snap),
            |_| Ok(true),
            |_| true,
            || Ok(true),
            || {},
            || {
                *clipboard.borrow_mut() = "huge field payload".into();
                Ok(true)
            },
            || FieldRead::TooLarge(b"huge field".to_vec()),
            |expected| *clipboard.borrow() == expected,
            |prefix| clipboard.borrow().as_bytes().starts_with(prefix),
            || None,
            || {},
            2,
        )
        .unwrap_err();
        assert!(err.to_string().contains("too long"), "{err}");
        assert_eq!(*clipboard.borrow(), "keep me");

        // Oversized capture with missing timestamp does NOT clobber a newer concurrent user copy.
        let clipboard = RefCell::new("keep me".to_owned());
        assert!(
            capture_field_with_steps(
                "__sentinel__",
                &target,
                || true,
                || ClipboardSnapshot::Text(clipboard.borrow().clone()),
                |text| {
                    *clipboard.borrow_mut() = text.to_owned();
                    Ok(())
                },
                |snap| apply_restore(&clipboard, snap),
                |_| Ok(true),
                |_| true,
                || Ok(true),
                || {},
                || {
                    *clipboard.borrow_mut() = "newer user copy".into();
                    Ok(true)
                },
                || FieldRead::TooLarge(b"huge field".to_vec()),
                |expected| *clipboard.borrow() == expected,
                |prefix| clipboard.borrow().as_bytes().starts_with(prefix),
                || None,
                || {},
                2,
            )
            .is_err()
        );
        assert_eq!(*clipboard.borrow(), "newer user copy");

        // Rich / file TARGETS are rejected as Unsupported instead of downgraded to plain text.
        assert_eq!(
            classify_targets("TARGETS\nTIMESTAMP\nUTF8_STRING\ntext/plain\n"),
            TargetKind::PlainText
        );
        assert_eq!(
            classify_targets("TARGETS\nUTF8_STRING\ntext/html\n"),
            TargetKind::Unsupported
        );
        assert_eq!(
            classify_targets("TARGETS\nUTF8_STRING\ntext/uri-list\nx-special/gnome-copied-files\n"),
            TargetKind::Unsupported
        );
        assert_eq!(
            classify_targets("TARGETS\nTIMESTAMP\nimage/png\n"),
            TargetKind::Png
        );

        // Terminal, missing (Wayland), and unknown-class targets are always rejected.
        for term in [
            "Gnome Terminal",
            "XTerm",
            "UXTerm",
            "URxvt",
            "Rxvt",
            "Hyper",
            "Rio",
        ] {
            let terminal = FocusTarget {
                window_id: "42".into(),
                app_name: Some(term.into()),
            };
            assert!(is_any_terminal(Some(&terminal)), "{term}");
            assert!(
                capture_focused_field(Some(&terminal), || true)
                    .unwrap_err()
                    .to_string()
                    .contains("terminal"),
                "{term}"
            );
        }
        assert!(
            capture_focused_field(None, || true)
                .unwrap_err()
                .to_string()
                .contains("X11")
        );
        let unknown_class = FocusTarget {
            window_id: "42".into(),
            app_name: None,
        };
        assert!(
            capture_focused_field(Some(&unknown_class), || true)
                .unwrap_err()
                .to_string()
                .contains("terminal")
        );
    }

    #[test]
    fn whole_field_replace_restores_clipboard_on_paste_and_keeps_on_manual() {
        let target = FocusTarget {
            window_id: "42".into(),
            app_name: Some("Firefox".into()),
        };
        let apply_restore = |clipboard: &RefCell<String>, snap: &ClipboardSnapshot| -> Result<()> {
            match snap {
                ClipboardSnapshot::Empty => clipboard.borrow_mut().clear(),
                ClipboardSnapshot::Text(t) => *clipboard.borrow_mut() = t.clone(),
                ClipboardSnapshot::Binary { .. } => {}
                ClipboardSnapshot::Unavailable => bail!("unavailable"),
            }
            Ok(())
        };

        // Attempted paste restores user's original clipboard after settle.
        let clipboard = RefCell::new("user clip".to_owned());
        let pasted = RefCell::new(None);
        let (outcome, restore_failed) = replace_field_with_steps(
            "Rewritten.",
            &target,
            || true,
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| apply_restore(&clipboard, snap),
            || {},
            |_| Ok(true),
            |_| true,
            |expected| *clipboard.borrow() == expected,
            || Ok(true),
            || {},
            || {
                *pasted.borrow_mut() = Some(clipboard.borrow().clone());
                Ok(true)
            },
            || {},
            |expected| *clipboard.borrow() == expected,
            || Some(10),
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::Attempted);
        assert!(!restore_failed);
        assert_eq!(pasted.borrow().as_deref(), Some("Rewritten."));
        assert_eq!(*clipboard.borrow(), "user clip");

        // Focus lost between Ctrl+A and Ctrl+V stops before Ctrl+V and leaves text on clipboard.
        let clipboard = RefCell::new("user clip".to_owned());
        let dest_ok = Cell::new(true);
        let (outcome, _) = replace_field_with_steps(
            "Rewritten.",
            &target,
            || true,
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| apply_restore(&clipboard, snap),
            || {},
            |_| Ok(true),
            |_| dest_ok.get(),
            |expected| *clipboard.borrow() == expected,
            || Ok(true),
            || dest_ok.set(false),
            || panic!("never send Ctrl+V after focus switched"),
            || {},
            |expected| *clipboard.borrow() == expected,
            || Some(10),
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::ManualRequired);
        assert_eq!(*clipboard.borrow(), "Rewritten.");

        // Cancellation between Ctrl+A and Ctrl+V never pastes and restores clipboard.
        let clipboard = RefCell::new("user clip".to_owned());
        let cancelled = Cell::new(false);
        let (outcome, _) = replace_field_with_steps(
            "Rewritten.",
            &target,
            || !cancelled.get(),
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| apply_restore(&clipboard, snap),
            || {},
            |_| Ok(true),
            |_| true,
            |expected| *clipboard.borrow() == expected,
            || Ok(true),
            || cancelled.set(true),
            || panic!("never send Ctrl+V after cancel"),
            || {},
            |expected| *clipboard.borrow() == expected,
            || Some(10),
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::Cancelled);
        assert_eq!(*clipboard.borrow(), "user clip");

        // If user copied something else during paste settle, do NOT overwrite it.
        let clipboard = RefCell::new("user clip".to_owned());
        let (outcome, _) = replace_field_with_steps(
            "Rewritten.",
            &target,
            || true,
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| apply_restore(&clipboard, snap),
            || {},
            |_| Ok(true),
            |_| true,
            |expected| *clipboard.borrow() == expected,
            || Ok(true),
            || {},
            || Ok(true),
            || {
                *clipboard.borrow_mut() = "newer user copy".into();
            },
            |expected| *clipboard.borrow() == expected,
            || Some(10),
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::Attempted);
        assert_eq!(*clipboard.borrow(), "newer user copy");

        // ManualRequired keeps the rewritten text on the clipboard for manual paste.
        let clipboard = RefCell::new("user clip".to_owned());
        let (outcome, _) = replace_field_with_steps(
            "Rewritten.",
            &target,
            || true,
            || ClipboardSnapshot::Text(clipboard.borrow().clone()),
            |text| {
                *clipboard.borrow_mut() = text.to_owned();
                Ok(())
            },
            |snap| apply_restore(&clipboard, snap),
            || {},
            |_| Ok(true),
            |_| false,
            |expected| *clipboard.borrow() == expected,
            || panic!("never select when destination check failed"),
            || {},
            || panic!("never paste when destination check failed"),
            || {},
            |expected| *clipboard.borrow() == expected,
            || Some(10),
        )
        .unwrap();
        assert_eq!(outcome, DeliveryOutcome::ManualRequired);
        assert_eq!(*clipboard.borrow(), "Rewritten.");
    }
}
