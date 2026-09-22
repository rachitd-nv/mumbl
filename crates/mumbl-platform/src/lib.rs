use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::Duration,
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

pub fn runtime_dir() -> PathBuf {
    env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| env::temp_dir().join(format!("mumbl-{}", unsafe { libc::geteuid() })))
        .join("mumbl")
}

pub fn socket_path() -> PathBuf {
    runtime_dir().join("control.sock")
}

pub fn model_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mumbl/models")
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
    if let Ok(output) = Command::new("pactl")
        .args(["-f", "json", "list", "sources"])
        .output()
        && output.status.success()
        && let Ok(sources) = serde_json::from_slice::<Vec<serde_json::Value>>(&output.stdout)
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
    let output = Command::new("pactl")
        .args(["list", "short", "sources"])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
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
    let output = Command::new("pactl")
        .arg("get-default-source")
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryOutcome {
    Attempted,
    ManualRequired,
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

pub fn focused_window() -> Option<FocusTarget> {
    if env::var("XDG_SESSION_TYPE").ok().as_deref() != Some("x11") || !command_exists("xdotool") {
        return None;
    }
    let output = Command::new("xdotool")
        .arg("getactivewindow")
        .output()
        .ok()?;
    let window_id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if window_id.is_empty() {
        return None;
    }
    let app_name = window_class_name(&window_id);
    Some(FocusTarget {
        window_id,
        app_name,
    })
}

/// The window's class name (for example `firefox`, `code`), tidied for display.
fn window_class_name(window_id: &str) -> Option<String> {
    let output = Command::new("xdotool")
        .args(["getwindowclassname", window_id])
        .output()
        .ok()?;
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if raw.is_empty() {
        return None;
    }
    // Classes look like "firefox", "Code", "org.gnome.Nautilus", "google-chrome".
    let last = raw.rsplit('.').next().unwrap_or(&raw);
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
    let mut child = if command == "xclip" {
        Command::new(command)
            .args(["-selection", "clipboard"])
            .stdin(Stdio::piped())
            .spawn()?
    } else {
        Command::new(command).stdin(Stdio::piped()).spawn()?
    };
    child
        .stdin
        .take()
        .context("clipboard stdin unavailable")?
        .write_all(text.as_bytes())?;
    if command == "xclip" {
        child.wait()?;
    }
    Ok(())
}

pub fn deliver_text(text: &str) -> Result<DeliveryOutcome> {
    deliver_text_to(text, None)
}

pub fn deliver_text_to(text: &str, target: Option<&FocusTarget>) -> Result<DeliveryOutcome> {
    copy_text(text)?;
    thread::sleep(Duration::from_millis(80));
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let status = if session == "x11" && command_exists("xdotool") {
        if let Some(target) = target {
            let activated = Command::new("xdotool")
                .args(["windowactivate", "--sync", &target.window_id])
                .status()?;
            if !activated.success() {
                return Ok(DeliveryOutcome::ManualRequired);
            }
        }
        Command::new("xdotool")
            .args(["key", "--clearmodifiers", "ctrl+v"])
            .status()?
    } else if session == "wayland" && command_exists("wtype") {
        Command::new("wtype")
            .args(["-M", "ctrl", "v", "-m", "ctrl"])
            .status()?
    } else {
        return Ok(DeliveryOutcome::ManualRequired);
    };
    if status.success() {
        Ok(DeliveryOutcome::Attempted)
    } else {
        Ok(DeliveryOutcome::ManualRequired)
    }
}

pub fn active_monitor() -> Option<MonitorRect> {
    if env::var("XDG_SESSION_TYPE").ok().as_deref() != Some("x11") {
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
    if !command_exists("xdotool") {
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

pub fn ensure_runtime_dir() -> Result<PathBuf> {
    let path = runtime_dir();
    fs::create_dir_all(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
