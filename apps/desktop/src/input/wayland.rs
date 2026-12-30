//! Wayland hold-to-talk through readable Linux keyboard devices. The desktop
//! cannot pass global key releases to ordinary clients on older GNOME, so an
//! explicit seat ACL grants read-only access when this feature is enabled.

use super::{Down, Shortcuts};
use crate::session::Shared;
use mumbl_core::hotkey;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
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
/// Which modifier each key is, left and right. Not right Alt: it is AltGr on
/// many layouts, which this can't see, and typing € must not start a take.
const MODIFIERS: [(u16, u8); 7] = [
    (KEY_LEFTCTRL as u16, hotkey::CTRL),
    (KEY_RIGHTCTRL as u16, hotkey::CTRL),
    (KEY_LEFTMETA as u16, hotkey::SUPER),
    (KEY_RIGHTMETA as u16, hotkey::SUPER),
    (56, hotkey::ALT),
    (42, hotkey::SHIFT),
    (54, hotkey::SHIFT),
];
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

/// The keys one keyboard holds down.
type Keys = BTreeSet<u16>;

fn apply(keys: &mut Keys, code: u16, value: i32) {
    // `key_state` can't re-read codes past its bitmap, such as mouse buttons.
    if usize::from(code) >= KEY_BYTES * 8 {
        return;
    }
    match value {
        0 => {
            keys.remove(&code);
        }
        1 => {
            keys.insert(code);
        }
        _ => {}
    }
}

/// All keyboards together, so a shortcut can span two.
fn together(devices: &HashMap<PathBuf, Keys>) -> Down {
    let mut down = Down::default();
    for &key in devices.values().flatten() {
        match MODIFIERS.iter().find(|(code, _)| *code == key) {
            Some((_, bit)) => down.modifiers |= bit,
            None => {
                down.keys.insert(key);
            }
        }
    }
    down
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

fn key_state(file: &File) -> std::io::Result<Keys> {
    let bits = read_bits(file, EVIOCGKEY)?;
    Ok((0..KEY_BYTES * 8)
        .filter(|&code| bit(&bits, code))
        .map(|code| code as u16)
        .collect())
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
    Keys(PathBuf, Keys),
    Disconnected(PathBuf),
}

fn read_device(mut file: File, path: PathBuf, sender: mpsc::Sender<DeviceMessage>) {
    let Ok(mut state) = key_state(&file) else {
        let _ = sender.send(DeviceMessage::Disconnected(path));
        return;
    };
    let mut previous = state.clone();
    if !previous.is_empty()
        && sender
            .send(DeviceMessage::Keys(path.clone(), previous.clone()))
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
                    apply(&mut state, event.code, event.value);
                }
                if state != previous {
                    previous.clone_from(&state);
                    if sender
                        .send(DeviceMessage::Keys(path.clone(), state.clone()))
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
        if state != previous {
            previous.clone_from(&state);
            if sender
                .send(DeviceMessage::Keys(path.clone(), state.clone()))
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
    let mut devices = HashMap::new();
    let mut shortcuts = Shortcuts::new(shared.clone());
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
        match receiver.recv_timeout(Duration::from_millis(250)) {
            Ok(DeviceMessage::Keys(path, keys)) => {
                devices.insert(path, keys);
            }
            Ok(DeviceMessage::Disconnected(path)) => {
                known.remove(&path);
                devices.remove(&path);
                if known.is_empty() {
                    shared.push_to_talk_ready.store(false, Ordering::SeqCst);
                    shared.repaint();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        shortcuts.update(together(&devices));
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
    fn keyboards_are_read_together_and_a_lost_one_lets_go() {
        let mut left = Keys::new();
        for (code, value) in [(29, 1), (32, 1), (32, 2), (0x113, 1)] {
            apply(&mut left, code, value);
        }
        // A key repeat changes nothing, and a mouse button isn't tracked.
        assert_eq!(left, Keys::from([29, 32]));
        let mut devices = HashMap::from([
            (PathBuf::from("left"), left),
            (PathBuf::from("right"), Keys::from([126, 56])),
        ]);
        assert_eq!(
            together(&devices),
            Down {
                modifiers: hotkey::CTRL | hotkey::SUPER | hotkey::ALT,
                keys: Keys::from([32]),
            }
        );
        devices.remove(Path::new("left"));
        assert_eq!(together(&devices).modifiers, hotkey::SUPER | hotkey::ALT);
    }
}
