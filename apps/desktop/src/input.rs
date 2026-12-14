//! X11 input: the hold-to-talk chord and dash button release via XInput2 raw
//! events, and the overlay window's input shape.

use crate::session::{Shared, lock};
use anyhow::{Context, Result, bail};
use eframe::egui;
use mumbl_core::SessionPhase;
use std::{
    sync::{Arc, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
mod wayland;

/// A chord released sooner than this after its press is a tap.
const TAP: Duration = Duration::from_millis(300);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ChordAction {
    Start,
    Stop,
    Nothing,
}

/// Hold-to-talk with optional tap-to-toggle: a tap leaves the recording
/// running, and the next press stops it.
#[derive(Default)]
pub(crate) struct ChordLatch {
    pressed_at: Option<Instant>,
    latched: bool,
}

impl ChordLatch {
    pub(crate) fn press(&mut self, now: Instant, recording: bool) -> ChordAction {
        if std::mem::take(&mut self.latched) && recording {
            return ChordAction::Stop;
        }
        self.pressed_at = Some(now);
        ChordAction::Start
    }

    pub(crate) fn release(&mut self, now: Instant, tap_to_toggle: bool) -> ChordAction {
        match self.pressed_at.take() {
            None => ChordAction::Nothing,
            Some(at) if tap_to_toggle && now.duration_since(at) < TAP => {
                self.latched = true;
                ChordAction::Nothing
            }
            Some(_) => ChordAction::Stop,
        }
    }
}

pub(crate) fn is_recording(shared: &Shared) -> bool {
    lock(&shared.machine).phase() == SessionPhase::Recording
}

/// Escape cancels a recording only when tap-to-toggle is on, since that is
/// when hands are off the chord.
pub(crate) fn cancel_on_escape(shared: &Shared) {
    if lock(&shared.config).tap_to_toggle && is_recording(shared) {
        *lock(&shared.escape_cancelled_at) = Some(Instant::now());
        shared.cancel();
    }
}

/// Restricts the X11 *input* shape of the fixed-size overlay window to the
/// visible pill, so clicks on the transparent margin fall through to whatever
/// is behind the overlay instead of being swallowed by the 196×54 window.
pub(crate) struct InputShape {
    pub(crate) connection: x11rb::rust_connection::RustConnection,
    pub(crate) window: u32,
    pub(crate) last: Option<(i16, i16, u16, u16)>,
}

impl InputShape {
    pub(crate) fn new(cc: &eframe::CreationContext<'_>) -> Option<Self> {
        use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
        use x11rb::protocol::shape::ConnectionExt as _;

        let window = match cc.window_handle().ok()?.as_raw() {
            RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok()?,
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            _ => return None,
        };
        let (connection, _) = x11rb::connect(None).ok()?;
        // Fail closed if the server has no Shape extension: the window then keeps
        // its default (full) input region, which is the previous behaviour.
        connection.shape_query_version().ok()?.reply().ok()?;
        Some(Self {
            connection,
            window,
            last: None,
        })
    }

    /// Set the input region to `visual` (in egui points), converted to window
    /// pixels. No-op when the region has not changed since the last call.
    pub(crate) fn apply(&mut self, visual: egui::Rect, pixels_per_point: f32) {
        use x11rb::{
            connection::Connection as _,
            protocol::{
                shape::{self, ConnectionExt as _},
                xproto::{ClipOrdering, Rectangle},
            },
        };

        // A little slack so the antialiased edge of the pill stays clickable.
        let region = visual.expand(2.0);
        let min = (region.min.to_vec2() * pixels_per_point).floor();
        let max = (region.max.to_vec2() * pixels_per_point).ceil();
        let rect = Rectangle {
            x: min.x.max(0.0) as i16,
            y: min.y.max(0.0) as i16,
            width: (max.x - min.x.max(0.0)).max(1.0) as u16,
            height: (max.y - min.y.max(0.0)).max(1.0) as u16,
        };
        let key = (rect.x, rect.y, rect.width, rect.height);
        if self.last == Some(key) {
            return;
        }
        self.last = Some(key);
        let _ = self
            .connection
            .shape_rectangles(
                shape::SO::SET,
                shape::SK::INPUT,
                ClipOrdering::UNSORTED,
                self.window,
                0,
                0,
                &[rect],
            )
            .and_then(|_| self.connection.flush());
    }
}

/// Listens for XInput2 raw key and button events and drives hold-to-talk from
/// them: the **Super + Ctrl** chord starts and stops a recording, and releasing
/// the left mouse button ends a recording that was started by holding the dash.
///
/// Raw events arrive regardless of which window has focus and cost nothing
/// while idle, unlike the earlier keymap polling. Every chord-key event still
/// re-reads the server keymap once, so a release lost to a screen lock or a
/// grab cannot leave the chord stuck "held".
pub(crate) fn run_x11_input_events(shared: Arc<Shared>) -> Result<()> {
    use x11rb::{
        connection::Connection,
        protocol::{
            Event,
            xinput::{self, ConnectionExt as _, Device, EventMask, XIEventMask},
            xproto::ConnectionExt as _,
        },
    };

    const CONTROL_LEFT: u32 = 0xffe3;
    const CONTROL_RIGHT: u32 = 0xffe4;
    const SUPER_LEFT: u32 = 0xffeb;
    const SUPER_RIGHT: u32 = 0xffec;
    const LEFT_BUTTON: u32 = 1;
    // Keys pressed with these held are shortcuts (Super+R itself, Ctrl+C),
    // which leave a highlight in place.
    const SHORTCUT_MODIFIERS: [u32; 6] = [
        CONTROL_LEFT,
        CONTROL_RIGHT,
        SUPER_LEFT,
        SUPER_RIGHT,
        0xffe9, // Alt_L
        0xffea, // Alt_R
    ];

    let (connection, screen_number) = x11rb::connect(None).context("connect to X11")?;
    let setup = connection.setup();
    let root = setup.roots[screen_number].root;
    let first = setup.min_keycode;
    let count = setup.max_keycode - setup.min_keycode + 1;
    let mapping = connection
        .get_keyboard_mapping(first, count)?
        .reply()
        .context("read X11 keyboard mapping")?;
    let per_key = usize::from(mapping.keysyms_per_keycode);
    let keycodes_for = |wanted: &[u32]| {
        mapping
            .keysyms
            .chunks(per_key)
            .enumerate()
            .filter(|(_, symbols)| symbols.iter().any(|symbol| wanted.contains(symbol)))
            .map(|(index, _)| first + u8::try_from(index).unwrap_or(0))
            .collect::<Vec<_>>()
    };
    let control_keycodes = keycodes_for(&[CONTROL_LEFT, CONTROL_RIGHT]);
    let super_keycodes = keycodes_for(&[SUPER_LEFT, SUPER_RIGHT]);
    if control_keycodes.is_empty() || super_keycodes.is_empty() {
        bail!("the X11 keyboard map has no Ctrl or Windows-logo (Super) key")
    }
    let shortcut_keycodes = keycodes_for(&SHORTCUT_MODIFIERS);
    let escape_keycodes = keycodes_for(&[0xff1b]);
    let modifier_keycodes = keycodes_for(&[
        0xffe1, 0xffe2, // Shift
        0xffe5, 0xffe6, // Caps and Shift Lock
        0xfe03, // AltGr
    ]);
    let is_chord_key = |keycode: u32| {
        u8::try_from(keycode)
            .is_ok_and(|code| control_keycodes.contains(&code) || super_keycodes.contains(&code))
    };

    // XI 2.1 or newer delivers raw events even while another client holds a
    // grab, which is what a lock screen does.
    let version = xinput::xi_query_version(&connection, 2, 2)
        .context("query XInput2")?
        .reply()
        .context("XInput2 is not available on this X server")?;
    if version.major_version < 2 {
        bail!(
            "XInput2 is required for hold-to-talk, server offers {}.{}",
            version.major_version,
            version.minor_version
        )
    }
    connection
        .xinput_xi_select_events(
            root,
            &[EventMask {
                deviceid: Device::ALL_MASTER.into(),
                mask: vec![
                    XIEventMask::RAW_KEY_PRESS
                        | XIEventMask::RAW_KEY_RELEASE
                        | XIEventMask::RAW_BUTTON_PRESS
                        | XIEventMask::RAW_BUTTON_RELEASE,
                ],
            }],
        )?
        .check()
        .context("subscribe to XInput2 raw events")?;
    shared.push_to_talk_ready.store(true, Ordering::SeqCst);
    shared.repaint();

    let keymap = || -> Result<[u8; 32]> { Ok(connection.query_keymap()?.reply()?.keys) };
    let any_down = |keys: &[u8], keycodes: &[u8]| {
        keycodes.iter().any(|keycode| {
            keys.get(usize::from(keycode / 8))
                .is_some_and(|value| value & (1 << (keycode % 8)) != 0)
        })
    };
    // Snapshot of the chord from the server keymap, taken on chord-key events.
    let chord_down = || -> Result<bool> {
        let keys = keymap()?;
        Ok(any_down(&keys, &control_keycodes) && any_down(&keys, &super_keycodes))
    };
    let deselected_at = |time: u32| shared.last_deselect_input.store(time, Ordering::SeqCst);
    let stop_if_recording = |what: &str| {
        if is_recording(&shared)
            && let Err(error) = shared.stop_recording()
        {
            shared.set_error(format!("stop {what}: {error:#}"));
        }
    };

    let mut held = false;
    let mut latch = ChordLatch::default();
    loop {
        let event = connection
            .wait_for_event()
            .context("read X11 input events")?;
        match event {
            Event::XinputRawKeyPress(key) | Event::XinputRawKeyRelease(key)
                if is_chord_key(key.detail) =>
            {
                let down = chord_down()?;
                let action = if down && !held {
                    held = true;
                    latch.press(Instant::now(), is_recording(&shared))
                } else if !down && held {
                    held = false;
                    latch.release(Instant::now(), lock(&shared.config).tap_to_toggle)
                } else {
                    ChordAction::Nothing
                };
                match action {
                    ChordAction::Start => {
                        if let Err(error) = shared.start_recording() {
                            shared.set_error(format!("start push-to-talk: {error:#}"));
                        }
                    }
                    ChordAction::Stop => stop_if_recording("push-to-talk"),
                    ChordAction::Nothing => {}
                }
            }
            Event::XinputRawKeyPress(key)
                if u8::try_from(key.detail).is_ok_and(|code| escape_keycodes.contains(&code)) =>
            {
                cancel_on_escape(&shared);
                if !any_down(&keymap()?, &shortcut_keycodes) {
                    deselected_at(key.time);
                }
            }
            // Typing replaces a highlight, and a plain click clears it.
            Event::XinputRawKeyPress(key)
                if !u8::try_from(key.detail).is_ok_and(|code| {
                    shortcut_keycodes.contains(&code) || modifier_keycodes.contains(&code)
                }) && !any_down(&keymap()?, &shortcut_keycodes) =>
            {
                deselected_at(key.time);
            }
            // Buttons 4-7 scroll, which keeps the highlight.
            Event::XinputRawButtonPress(button) if (1..=3).contains(&button.detail) => {
                deselected_at(button.time);
            }
            Event::XinputRawButtonRelease(button)
                if button.detail == LEFT_BUTTON
                    && shared.mouse_release_pending.swap(false, Ordering::SeqCst) =>
            {
                stop_if_recording("mouse hold-to-talk");
            }
            _ => {}
        }
    }
}

pub(crate) fn start_push_to_talk(shared: Arc<Shared>) {
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    if session != "x11" {
        #[cfg(target_os = "linux")]
        wayland::start_wayland_input_events(shared);
        return;
    }
    let worker = shared.clone();
    let spawned = thread::Builder::new()
        .name("mumbl-x11-input".into())
        .spawn(move || {
            if let Err(error) = run_x11_input_events(worker.clone()) {
                worker.push_to_talk_ready.store(false, Ordering::SeqCst);
                worker.mouse_release_pending.store(false, Ordering::SeqCst);
                worker.set_error(format!("push-to-talk unavailable: {error:#}"));
            }
        });
    if let Err(error) = spawned {
        shared.set_error(format!(
            "push-to-talk unavailable: could not start input thread: {error}"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_latch_holds_taps_and_toggles() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);

        // Hold: a long press stops on release, whatever the setting.
        let mut latch = ChordLatch::default();
        assert_eq!(latch.press(ms(0), false), ChordAction::Start);
        assert_eq!(latch.release(ms(800), true), ChordAction::Stop);

        // Setting off: a tap still stops on release.
        assert_eq!(latch.press(ms(1000), false), ChordAction::Start);
        assert_eq!(latch.release(ms(1100), false), ChordAction::Stop);

        // Tap: keep recording; the next press stops and its release is ignored.
        assert_eq!(latch.press(ms(2000), false), ChordAction::Start);
        assert_eq!(latch.release(ms(2100), true), ChordAction::Nothing);
        assert_eq!(latch.press(ms(5000), true), ChordAction::Stop);
        assert_eq!(latch.release(ms(5050), true), ChordAction::Nothing);

        // A latched take that ended elsewhere (Escape, cap): the press starts anew.
        assert_eq!(latch.press(ms(6000), false), ChordAction::Start);
        assert_eq!(latch.release(ms(6100), true), ChordAction::Nothing);
        assert_eq!(latch.press(ms(9000), false), ChordAction::Start);
    }
}
