//! X11 input: the hold-to-talk chord, an optional mouse side button and dash
//! button release via XInput2 raw events, and the overlay window's input shape.

use crate::session::{Shared, lock};
use anyhow::{Context, Result, bail};
use eframe::egui;
use mumbl_core::{SessionPhase, ShortcutMode};
use std::{
    sync::{Arc, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
mod wayland;

/// A chord released sooner than this after its press is a tap.
const TAP: Duration = Duration::from_millis(300);
/// The second tap of a double-tap starts within this long of the first's release.
pub(crate) const DOUBLE_TAP: Duration = Duration::from_millis(400);
/// A press this long after a tap no longer belongs to its take.
const STALE_TAP: Duration = Duration::from_secs(1);

/// Counts chord presses. A press and a delayed stop each hold it while they
/// decide, so one never acts on a take the other just changed.
pub(crate) type Presses = Arc<std::sync::Mutex<u64>>;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ChordAction {
    Start,
    Stop,
    /// Stop after [`DOUBLE_TAP`] unless the chord is pressed again first.
    StopLater,
    Nothing,
}

/// Turns chord presses and releases into recording starts and stops for the
/// chosen [`ShortcutMode`]. A latched take keeps recording until the next press.
#[derive(Default)]
pub(crate) struct ChordLatch {
    pressed_at: Option<Instant>,
    /// When the last tap was released, for a double-tap.
    tapped_at: Option<Instant>,
    latched: bool,
    /// The mode at the last press, so a change in Settings mid-press can't
    /// strand the take.
    mode: ShortcutMode,
}

impl ChordLatch {
    pub(crate) fn press(
        &mut self,
        now: Instant,
        recording: bool,
        mode: ShortcutMode,
    ) -> ChordAction {
        let tapped = self.tapped_at.take();
        // A Hold or double-tap tap whose take is still waiting for this press,
        // even if the mode changed since.
        let waiting = self.mode == ShortcutMode::HoldOrDoubleTap
            && recording
            && tapped.is_some_and(|at| now.duration_since(at) < STALE_TAP);
        self.mode = mode;
        if std::mem::take(&mut self.latched) && recording {
            return ChordAction::Stop;
        }
        let second_tap = tapped.is_some_and(|at| now.duration_since(at) < DOUBLE_TAP);
        match mode {
            // The first tap's take is still waiting for this press.
            _ if waiting => {
                if second_tap && mode == ShortcutMode::HoldOrDoubleTap {
                    self.latched = true;
                } else {
                    // Too late for a double-tap, or the mode changed: carry on
                    // as a hold, so the release ends the take.
                    self.pressed_at = Some(now);
                    if mode == ShortcutMode::DoubleTapOnly {
                        self.mode = ShortcutMode::Hold;
                    }
                }
                ChordAction::Nothing
            }
            ShortcutMode::DoubleTapOnly if second_tap && !recording => {
                self.latched = true;
                ChordAction::Start
            }
            ShortcutMode::DoubleTapOnly => {
                self.pressed_at = Some(now);
                ChordAction::Nothing
            }
            _ => {
                self.pressed_at = Some(now);
                ChordAction::Start
            }
        }
    }

    pub(crate) fn release(&mut self, now: Instant) -> ChordAction {
        let Some(at) = self.pressed_at.take() else {
            return ChordAction::Nothing;
        };
        let tap = now.duration_since(at) < TAP;
        match self.mode {
            ShortcutMode::Tap if tap => {
                self.latched = true;
                ChordAction::Nothing
            }
            ShortcutMode::HoldOrDoubleTap if tap => {
                self.tapped_at = Some(now);
                ChordAction::StopLater
            }
            ShortcutMode::DoubleTapOnly => {
                self.tapped_at = tap.then_some(now);
                ChordAction::Nothing
            }
            _ => ChordAction::Stop,
        }
    }
}

/// The side-button shortcut held now. A press counts only on the grabbed
/// button, and it lasts until that button's release, which the active grab
/// still delivers after a change in Settings.
#[derive(Default)]
pub(crate) struct SideButton {
    pressed: Option<u8>,
}

impl SideButton {
    /// True when this press starts holding the shortcut.
    pub(crate) fn press(&mut self, button: u8, grabbed: Option<u8>) -> bool {
        let starts = self.pressed.is_none() && grabbed == Some(button);
        if starts {
            self.pressed = Some(button);
        }
        starts
    }

    /// True when this release ends holding the shortcut.
    pub(crate) fn release(&mut self, button: u8) -> bool {
        let ends = self.pressed == Some(button);
        if ends {
            self.pressed = None;
        }
        ends
    }

    pub(crate) fn held(&self) -> bool {
        self.pressed.is_some()
    }
}

/// Stops take `id` after [`DOUBLE_TAP`] unless the chord is pressed first.
pub(crate) fn stop_unless_tapped_again(shared: &Arc<Shared>, id: u64, presses: &Presses) {
    let seen = *lock(presses);
    let stop = {
        let (shared, presses) = (shared.clone(), presses.clone());
        move |wait| {
            thread::sleep(wait);
            let count = lock(&presses);
            if *count == seen
                && let Err(error) = shared.stop_recording_if_id(id)
            {
                shared.set_error(format!("stop push-to-talk: {error:#}"));
            }
            drop(count);
        }
    };
    let spawned = thread::Builder::new()
        .name("mumbl-double-tap".into())
        .spawn({
            let stop = stop.clone();
            move || stop(DOUBLE_TAP)
        });
    if spawned.is_err() {
        // Never leave a single tap recording: treat it as a short hold.
        stop(Duration::ZERO);
    }
}

pub(crate) fn is_recording(shared: &Shared) -> bool {
    lock(&shared.machine).phase() == SessionPhase::Recording
}

/// Escape cancels a recording in a hands-free shortcut mode, since that is
/// when hands are off the chord, and in Hold mode when the user opted in.
pub(crate) fn cancel_on_escape(shared: &Shared) {
    if escape_cancels(&lock(&shared.config)) && is_recording(shared) {
        *lock(&shared.escape_cancelled_at) = Some(Instant::now());
        shared.cancel();
    }
}

pub(crate) fn escape_cancels(config: &mumbl_core::UserConfig) -> bool {
    config.shortcut_mode().hands_free() || config.cancel_any_mode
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
            xproto::{self, ConnectionExt as _, GrabMode, ModMask},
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
    shared.x11_input_ready.store(true, Ordering::SeqCst);
    shared.repaint();

    // A passive grab, so the side button that dictates doesn't also go Back
    // in the browser. Only the chosen button is grabbed, and its presses come
    // from the grab's core events: those use the logical (remapped) button
    // and arrive only while Mumbl holds the grab.
    let mut grabbed: Option<u8> = None;
    let mut chosen: Option<u8> = None;
    let grab_mouse_shortcut = |grabbed: &mut Option<u8>, chosen: &mut Option<u8>| -> Result<()> {
        let wanted = lock(&shared.config).mouse_shortcut.x11_button();
        if wanted == *chosen {
            return Ok(());
        }
        *chosen = wanted;
        if let Some(old) = grabbed.take() {
            connection.ungrab_button(xproto::ButtonIndex::from(old), root, ModMask::ANY)?;
        }
        if let Some(button) = wanted {
            let grab = connection
                .grab_button(
                    false,
                    root,
                    xproto::EventMask::BUTTON_PRESS | xproto::EventMask::BUTTON_RELEASE,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    x11rb::NONE,
                    x11rb::NONE,
                    xproto::ButtonIndex::from(button),
                    ModMask::ANY,
                )?
                .check();
            match grab {
                Ok(()) => *grabbed = Some(button),
                Err(_) => shared.set_error(format!(
                    "Another app already uses mouse button {button}, so it can't start dictation. Close that app, then choose the button again."
                )),
            }
        }
        connection.flush()?;
        Ok(())
    };
    grab_mouse_shortcut(&mut grabbed, &mut chosen)?;
    let fd = {
        use std::os::fd::AsRawFd;
        connection.stream().as_raw_fd()
    };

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
    let mut side = SideButton::default();
    let mut latch = ChordLatch::default();
    let presses = Presses::default();
    let mut started = None;
    loop {
        grab_mouse_shortcut(&mut grabbed, &mut chosen)?;
        let Some(event) = connection
            .poll_for_event()
            .context("read X11 input events")?
        else {
            // Wake at least every 250 ms, so a new mouse-button choice takes
            // effect before the next click.
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd for the connection's open socket.
            unsafe { libc::poll(&mut poll, 1, 250) };
            continue;
        };
        let trigger = match &event {
            Event::XinputRawKeyPress(key) | Event::XinputRawKeyRelease(key)
                if is_chord_key(key.detail) =>
            {
                Some(chord_down()? || side.held())
            }
            Event::ButtonPress(button) if side.press(button.detail, grabbed) => Some(true),
            Event::ButtonRelease(button) if side.release(button.detail) => Some(chord_down()?),
            _ => None,
        };
        match event {
            _ if let Some(down) = trigger => {
                let action = if down && !held {
                    held = true;
                    let mode = lock(&shared.config).shortcut_mode();
                    let mut count = lock(&presses);
                    *count += 1;
                    latch.press(Instant::now(), is_recording(&shared), mode)
                } else if !down && held {
                    held = false;
                    latch.release(Instant::now())
                } else {
                    ChordAction::Nothing
                };
                match action {
                    ChordAction::Start => match shared.start_recording_with_id() {
                        Ok(id) => started = Some(id),
                        // Keep the last id: a late delayed stop's take still ends on release.
                        Err(error) => shared.set_error(format!("start push-to-talk: {error:#}")),
                    },
                    // Only the take the chord started, as on Wayland.
                    ChordAction::Stop => {
                        if let Some(id) = started.take()
                            && let Err(error) = shared.stop_recording_if_id(id)
                        {
                            shared.set_error(format!("stop push-to-talk: {error:#}"));
                        }
                    }
                    ChordAction::StopLater => {
                        if let Some(id) = started {
                            stop_unless_tapped_again(&shared, id, &presses);
                        }
                    }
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
                worker.x11_input_ready.store(false, Ordering::SeqCst);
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
    fn escape_cancels_hands_free_modes_and_hold_only_when_opted_in() {
        use mumbl_core::{ShortcutMode, UserConfig};
        let mut config = UserConfig::default();
        assert!(!escape_cancels(&config));
        config.cancel_any_mode = true;
        assert!(escape_cancels(&config));
        config.cancel_any_mode = false;
        for mode in ShortcutMode::ALL {
            config.set_shortcut_mode(mode);
            assert_eq!(escape_cancels(&config), mode != ShortcutMode::Hold);
        }
        let old: UserConfig = serde_json::from_str(r#"{"model":"tiny.en"}"#).unwrap();
        assert!(!old.cancel_any_mode);
    }

    #[test]
    fn side_button_counts_only_the_grabbed_button_through_its_release() {
        let mut side = SideButton::default();
        // Not grabbed (Off, or another app holds the grab): never a press.
        assert!(!side.press(8, None));
        assert!(!side.press(9, Some(8)));
        assert!(side.press(8, Some(8)) && side.held());
        // A second press while held is not a new press.
        assert!(!side.press(8, Some(8)));
        // Settings switched to Off mid-hold: the release still ends the hold.
        assert!(!side.release(9));
        assert!(side.release(8) && !side.held());
        assert!(!side.release(8));
    }

    #[test]
    fn chord_latch_holds_taps_and_toggles() {
        use ShortcutMode::{Hold, Tap};
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);

        // Hold: a long press stops on release, whatever the setting.
        let mut latch = ChordLatch::default();
        assert_eq!(latch.press(ms(0), false, Tap), ChordAction::Start);
        assert_eq!(latch.release(ms(800)), ChordAction::Stop);

        // Setting off: a tap still stops on release.
        assert_eq!(latch.press(ms(1000), false, Hold), ChordAction::Start);
        assert_eq!(latch.release(ms(1100)), ChordAction::Stop);

        // Tap: keep recording; the next press stops and its release is ignored.
        assert_eq!(latch.press(ms(2000), false, Tap), ChordAction::Start);
        assert_eq!(latch.release(ms(2100)), ChordAction::Nothing);
        assert_eq!(latch.press(ms(5000), true, Tap), ChordAction::Stop);
        assert_eq!(latch.release(ms(5050)), ChordAction::Nothing);

        // A latched take that ended elsewhere (Escape, cap): the press starts anew.
        assert_eq!(latch.press(ms(6000), false, Tap), ChordAction::Start);
        assert_eq!(latch.release(ms(6100)), ChordAction::Nothing);
        assert_eq!(latch.press(ms(9000), false, Tap), ChordAction::Start);
    }

    #[test]
    fn chord_latch_double_tap_locks_a_hold() {
        use ShortcutMode::HoldOrDoubleTap as Mode;
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let mut latch = ChordLatch::default();

        // A hold still stops on release.
        assert_eq!(latch.press(ms(0), false, Mode), ChordAction::Start);
        assert_eq!(latch.release(ms(800)), ChordAction::Stop);

        // Double-tap: one take that keeps recording until the next press.
        assert_eq!(latch.press(ms(1000), false, Mode), ChordAction::Start);
        assert_eq!(latch.release(ms(1100)), ChordAction::StopLater);
        assert_eq!(latch.press(ms(1300), true, Mode), ChordAction::Nothing);
        assert_eq!(latch.release(ms(1350)), ChordAction::Nothing);
        assert_eq!(latch.press(ms(9000), true, Mode), ChordAction::Stop);
        assert_eq!(latch.release(ms(9050)), ChordAction::Nothing);

        // A single tap's take stops after the window; the next press starts anew.
        assert_eq!(latch.press(ms(10_000), false, Mode), ChordAction::Start);
        assert_eq!(latch.release(ms(10_100)), ChordAction::StopLater);
        assert_eq!(latch.press(ms(12_000), false, Mode), ChordAction::Start);
        assert_eq!(latch.release(ms(13_000)), ChordAction::Stop);

        // A press just after the window, before the delayed stop landed,
        // continues that take as a hold.
        assert_eq!(latch.press(ms(14_000), false, Mode), ChordAction::Start);
        assert_eq!(latch.release(ms(14_100)), ChordAction::StopLater);
        assert_eq!(latch.press(ms(14_520), true, Mode), ChordAction::Nothing);
        assert_eq!(latch.release(ms(16_000)), ChordAction::Stop);
    }

    #[test]
    fn chord_latch_double_tap_only_ignores_holds_and_single_taps() {
        use ShortcutMode::DoubleTapOnly as Mode;
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let mut latch = ChordLatch::default();

        // Holds and lone taps do nothing.
        assert_eq!(latch.press(ms(0), false, Mode), ChordAction::Nothing);
        assert_eq!(latch.release(ms(800)), ChordAction::Nothing);
        assert_eq!(latch.press(ms(900), false, Mode), ChordAction::Nothing);
        assert_eq!(latch.release(ms(1000)), ChordAction::Nothing);
        assert_eq!(latch.press(ms(2000), false, Mode), ChordAction::Nothing);

        // Double-tap starts; one press finishes.
        assert_eq!(latch.release(ms(2100)), ChordAction::Nothing);
        assert_eq!(latch.press(ms(2300), false, Mode), ChordAction::Start);
        assert_eq!(latch.release(ms(2350)), ChordAction::Nothing);
        assert_eq!(latch.press(ms(8000), true, Mode), ChordAction::Stop);
        assert_eq!(latch.release(ms(8050)), ChordAction::Nothing);

        // A long first press is not the first tap of a double-tap.
        assert_eq!(latch.press(ms(9000), false, Mode), ChordAction::Nothing);
        assert_eq!(latch.release(ms(9500)), ChordAction::Nothing);
        assert_eq!(latch.press(ms(9600), false, Mode), ChordAction::Nothing);
    }

    #[test]
    fn a_release_uses_the_mode_of_its_press() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        // Switching to Double-tap during a hold still ends the hold.
        let mut latch = ChordLatch::default();
        assert_eq!(
            latch.press(ms(0), false, ShortcutMode::Hold),
            ChordAction::Start
        );
        assert_eq!(latch.release(ms(900)), ChordAction::Stop);
        // A press long after a lone tap is not part of that tap's take.
        let mode = ShortcutMode::HoldOrDoubleTap;
        assert_eq!(latch.press(ms(1000), false, mode), ChordAction::Start);
        assert_eq!(latch.release(ms(1100)), ChordAction::StopLater);
        assert_eq!(latch.press(ms(5000), true, mode), ChordAction::Start);
        assert_eq!(latch.release(ms(5900)), ChordAction::Stop);

        // Switching to Hold inside the window: the press holds the tapped
        // take, and its release ends it.
        assert_eq!(latch.press(ms(6000), false, mode), ChordAction::Start);
        assert_eq!(latch.release(ms(6100)), ChordAction::StopLater);
        let hold = ShortcutMode::Hold;
        assert_eq!(latch.press(ms(6200), true, hold), ChordAction::Nothing);
        assert_eq!(latch.release(ms(7000)), ChordAction::Stop);
        // The same with a switch to Double-tap, where a press alone does nothing.
        assert_eq!(latch.press(ms(8000), false, mode), ChordAction::Start);
        assert_eq!(latch.release(ms(8100)), ChordAction::StopLater);
        let double = ShortcutMode::DoubleTapOnly;
        assert_eq!(latch.press(ms(8200), true, double), ChordAction::Nothing);
        assert_eq!(latch.release(ms(8250)), ChordAction::Stop);
    }

    #[test]
    fn the_delayed_stop_skips_a_take_pressed_again() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(Shared::from_files(
            dir.path().join("config.json"),
            dir.path().join("history.jsonl"),
            None,
        ));
        let id = lock(&shared.machine).start().unwrap();
        let presses = Presses::default();
        stop_unless_tapped_again(&shared, id, &presses);
        *lock(&presses) += 1;
        thread::sleep(DOUBLE_TAP + Duration::from_millis(200));
        assert!(lock(&shared.error).is_none());
        assert!(is_recording(&shared));

        // Without a press it stops the take. This one has no recorder, so
        // the attempt shows up as an error.
        stop_unless_tapped_again(&shared, id, &presses);
        thread::sleep(DOUBLE_TAP + Duration::from_millis(200));
        assert!(lock(&shared.error).is_some());
    }
}
