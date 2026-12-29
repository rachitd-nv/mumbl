//! Wayland hold-to-talk through readable Linux keyboard devices. The desktop
//! cannot pass global key releases to ordinary clients on older GNOME, so an
//! explicit seat ACL grants read-only access when this feature is enabled.

use super::{ChordAction, ChordLatch, cancel_on_escape, is_recording, stop_unless_tapped_again};
use crate::session::{Shared, lock};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::Read,
    os::fd::AsRawFd,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};

const KEY_LEFTCTRL: usize = 29;
const KEY_RIGHTCTRL: usize = 97;
const KEY_LEFTMETA: usize = 125;
const KEY_RIGHTMETA: usize = 126;
const KEY_ESC: usize = 1;
const EV_KEY: u32 = 1;
const EV_SYN: u16 = 0;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
const KEY_BYTES: usize = 32;

#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    time: libc::timeval,
    event_type: u16,
    code: u16,
    value: i32,
}

// _IOC(_IOC_READ, 'E', number, KEY_BYTES) from linux/input.h.
const fn evdev_read_request(number: u32) -> libc::c_ulong {
    ((2_u64 << 30) | ((KEY_BYTES as u64) << 16) | ((b'E' as u64) << 8) | number as u64)
        as libc::c_ulong
}
const EVIOCGKEY: libc::c_ulong = evdev_read_request(0x18);
const EVIOCGBIT_KEYS: libc::c_ulong = evdev_read_request(0x20 + EV_KEY);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Modifiers {
    ctrl: bool,
    super_key: bool,
    escape: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct KeyState {
    left_ctrl: bool,
    right_ctrl: bool,
    left_super: bool,
    right_super: bool,
    escape: bool,
}

impl KeyState {
    fn modifiers(self) -> Modifiers {
        Modifiers {
            ctrl: self.left_ctrl || self.right_ctrl,
            super_key: self.left_super || self.right_super,
            escape: self.escape,
        }
    }

    fn apply(&mut self, code: u16, value: i32) {
        let key = match usize::from(code) {
            KEY_LEFTCTRL => &mut self.left_ctrl,
            KEY_RIGHTCTRL => &mut self.right_ctrl,
            KEY_LEFTMETA => &mut self.left_super,
            KEY_RIGHTMETA => &mut self.right_super,
            KEY_ESC => &mut self.escape,
            _ => return,
        };
        if value == 0 || value == 1 {
            *key = value == 1;
        }
    }
}

fn bit(bits: &[u8; KEY_BYTES], code: usize) -> bool {
    bits[code / 8] & (1 << (code % 8)) != 0
}

fn read_bits(file: &File, request: libc::c_ulong) -> std::io::Result<[u8; KEY_BYTES]> {
    let mut bits = [0_u8; KEY_BYTES];
    let read = unsafe { libc::ioctl(file.as_raw_fd(), request, bits.as_mut_ptr()) };
    if read < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(bits)
}

fn key_state(file: &File) -> std::io::Result<KeyState> {
    let bits = read_bits(file, EVIOCGKEY)?;
    Ok(KeyState {
        left_ctrl: bit(&bits, KEY_LEFTCTRL),
        right_ctrl: bit(&bits, KEY_RIGHTCTRL),
        left_super: bit(&bits, KEY_LEFTMETA),
        right_super: bit(&bits, KEY_RIGHTMETA),
        escape: bit(&bits, KEY_ESC),
    })
}

fn is_keyboard(file: &File) -> bool {
    let Ok(bits) = read_bits(file, EVIOCGBIT_KEYS) else {
        return false;
    };
    [KEY_LEFTCTRL, KEY_RIGHTCTRL, KEY_LEFTMETA, KEY_RIGHTMETA]
        .iter()
        .any(|&code| bit(&bits, code))
}

enum DeviceMessage {
    Modifiers(PathBuf, Modifiers),
    Disconnected(PathBuf),
}

#[derive(Default)]
struct ChordTracker {
    devices: HashMap<PathBuf, Modifiers>,
    held: bool,
}

impl ChordTracker {
    fn update(&mut self, path: PathBuf, state: Option<Modifiers>) -> Option<bool> {
        match state {
            Some(state) => {
                self.devices.insert(path, state);
            }
            None => {
                self.devices.remove(&path);
            }
        }
        let down = self.devices.values().any(|state| state.ctrl)
            && self.devices.values().any(|state| state.super_key);
        if down == self.held {
            return None;
        }
        self.held = down;
        Some(down)
    }
}

fn read_device(mut file: File, path: PathBuf, sender: mpsc::Sender<DeviceMessage>) {
    let Ok(mut state) = key_state(&file) else {
        let _ = sender.send(DeviceMessage::Disconnected(path));
        return;
    };
    let mut previous = state.modifiers();
    if previous != Modifiers::default()
        && sender
            .send(DeviceMessage::Modifiers(path.clone(), previous))
            .is_err()
    {
        return;
    }
    let mut buffer = [0_u8; std::mem::size_of::<InputEvent>() * 64];
    let mut resync = false;
    'device: loop {
        // A seat switch can remove our ACL while an already-open descriptor
        // remains readable. Close it promptly when access is revoked.
        if !can_read(&path) {
            break;
        }
        let mut descriptor = libc::pollfd {
            fd: file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut descriptor, 1, 200) };
        if ready < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break;
        }
        if descriptor.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            break;
        }
        if !can_read(&path) {
            break;
        }
        if ready > 0 {
            let count = match file.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            for bytes in buffer[..count].chunks_exact(std::mem::size_of::<InputEvent>()) {
                let event =
                    unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<InputEvent>()) };
                if event.event_type == EV_SYN && event.code == SYN_DROPPED {
                    resync = true;
                } else if resync && event.event_type == EV_SYN && event.code == SYN_REPORT {
                    let Ok(current) = key_state(&file) else {
                        break 'device;
                    };
                    state = current;
                    resync = false;
                } else if !resync && u32::from(event.event_type) == EV_KEY {
                    state.apply(event.code, event.value);
                }
                let current = state.modifiers();
                if current != previous {
                    previous = current;
                    if sender
                        .send(DeviceMessage::Modifiers(path.clone(), current))
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
        let Ok(current) = key_state(&file) else {
            break;
        };
        state = current;
        if state.modifiers() != previous {
            previous = state.modifiers();
            if sender
                .send(DeviceMessage::Modifiers(path.clone(), previous))
                .is_err()
            {
                return;
            }
        }
    }
    let _ = sender.send(DeviceMessage::Disconnected(path));
}

fn can_read(path: &Path) -> bool {
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(path.as_ptr(), libc::R_OK) == 0 }
}

fn discover_keyboards(known: &mut HashSet<PathBuf>, sender: &mpsc::Sender<DeviceMessage>) {
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_name().to_string_lossy().starts_with("event") || known.contains(&path) {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).open(&path) else {
            continue;
        };
        if !is_keyboard(&file) {
            continue;
        }
        let thread_sender = sender.clone();
        let thread_path = path.clone();
        if thread::Builder::new()
            .name("mumbl-wayland-keyboard".into())
            .spawn(move || read_device(file, thread_path, thread_sender))
            .is_ok()
        {
            known.insert(path);
        }
    }
}

fn run(shared: Arc<Shared>) {
    let (sender, receiver) = mpsc::channel();
    let mut known = HashSet::new();
    let mut tracker = ChordTracker::default();
    let mut started_session = None;
    let mut latch = ChordLatch::default();
    let presses = super::Presses::default();
    let mut last_scan = Instant::now() - Duration::from_secs(3);
    loop {
        if last_scan.elapsed() >= Duration::from_secs(2) {
            discover_keyboards(&mut known, &sender);
            let ready = !known.is_empty();
            if shared.push_to_talk_ready.swap(ready, Ordering::SeqCst) != ready {
                shared.repaint();
            }
            last_scan = Instant::now();
        }
        let event = match receiver.recv_timeout(Duration::from_millis(250)) {
            Ok(DeviceMessage::Modifiers(path, state)) => {
                if state.escape {
                    cancel_on_escape(&shared);
                }
                tracker.update(path, Some(state))
            }
            Ok(DeviceMessage::Disconnected(path)) => {
                known.remove(&path);
                let change = tracker.update(path, None);
                if known.is_empty() {
                    shared.push_to_talk_ready.store(false, Ordering::SeqCst);
                    shared.repaint();
                }
                change
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let action = match event {
            Some(true) if !super::press_counts(&shared, &mut latch, started_session) => {
                ChordAction::Nothing
            }
            Some(true) => {
                let mode = lock(&shared.config).shortcut_mode();
                let mut count = lock(&presses);
                *count += 1;
                latch.press(Instant::now(), is_recording(&shared), mode)
            }
            Some(false) => latch.release(Instant::now()),
            None => ChordAction::Nothing,
        };
        match action {
            ChordAction::Start => match super::start_from_shortcut(&shared) {
                Some(Ok(id)) => started_session = Some(id),
                // Keep the last id: a late delayed stop's take still ends on release.
                Some(Err(error)) => shared.set_error(format!("start push-to-talk: {error:#}")),
                None => {}
            },
            ChordAction::Stop => {
                if let Some(id) = started_session.take()
                    && let Err(error) = shared.stop_recording_if_id(id)
                {
                    shared.set_error(format!("stop push-to-talk: {error:#}"));
                }
            }
            // Keep the id: the delayed stop may not happen.
            ChordAction::StopLater => {
                if let Some(id) = started_session {
                    stop_unless_tapped_again(&shared, id, &presses);
                }
            }
            ChordAction::Nothing => {}
        }
    }
}

pub(super) fn start_wayland_input_events(shared: Arc<Shared>) {
    let _ = thread::Builder::new()
        .name("mumbl-wayland-input".into())
        .spawn(move || run(shared));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_tracks_press_release_and_device_loss() {
        let mut tracker = ChordTracker::default();
        let keyboard = PathBuf::from("keyboard");
        assert_eq!(
            tracker.update(
                keyboard.clone(),
                Some(Modifiers {
                    ctrl: true,
                    super_key: false,
                    ..Modifiers::default()
                })
            ),
            None
        );
        assert_eq!(
            tracker.update(
                keyboard.clone(),
                Some(Modifiers {
                    ctrl: true,
                    super_key: true,
                    ..Modifiers::default()
                })
            ),
            Some(true)
        );
        assert_eq!(
            tracker.update(
                keyboard.clone(),
                Some(Modifiers {
                    ctrl: true,
                    super_key: true,
                    ..Modifiers::default()
                })
            ),
            None
        );
        assert_eq!(
            tracker.update(
                keyboard.clone(),
                Some(Modifiers {
                    ctrl: false,
                    super_key: true,
                    ..Modifiers::default()
                })
            ),
            Some(false)
        );
        assert_eq!(
            tracker.update(
                keyboard.clone(),
                Some(Modifiers {
                    ctrl: true,
                    super_key: true,
                    ..Modifiers::default()
                })
            ),
            Some(true)
        );
        assert_eq!(tracker.update(keyboard, None), Some(false));
    }

    #[test]
    fn chord_can_span_two_keyboards() {
        let mut tracker = ChordTracker::default();
        assert_eq!(
            tracker.update(
                PathBuf::from("left"),
                Some(Modifiers {
                    ctrl: true,
                    super_key: false,
                    ..Modifiers::default()
                })
            ),
            None
        );
        assert_eq!(
            tracker.update(
                PathBuf::from("right"),
                Some(Modifiers {
                    ctrl: false,
                    super_key: true,
                    ..Modifiers::default()
                })
            ),
            Some(true)
        );
        assert_eq!(tracker.update(PathBuf::from("right"), None), Some(false));
    }
}
