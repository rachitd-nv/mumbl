//! Global shortcuts: what a press of each does on X11 and Wayland, the X11
//! listener (XInput2 raw events), and the overlay window's input shape.

use crate::session::{Shared, lock};
use anyhow::{Context, Result, bail};
use eframe::egui;
use mumbl_core::{Hotkey, SessionPhase, ShortcutMode, UserConfig, hotkey};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};
use x11rb::protocol::xkb;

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

/// Whether a shortcut press counts. While paused from the tray it counts only
/// on the take the shortcut itself started (`started`) while that records;
/// any other press clears the latch, so no tap from the pause carries over
/// to after Resume.
fn press_counts(shared: &Shared, latch: &mut ChordLatch, started: Option<u64>) -> bool {
    let own_take = {
        let machine = lock(&shared.machine);
        machine.phase() == SessionPhase::Recording && Some(machine.id()) == started
    };
    let ignored = shared.shortcuts_paused.load(Ordering::SeqCst) && !own_take;
    if ignored {
        *latch = ChordLatch::default();
    }
    !ignored
}

/// Starts a take from the shortcut, or `None` while it is paused from the
/// tray. Only starting is paused: stopping a take still works.
fn start_from_shortcut(shared: &Arc<Shared>, raw: bool) -> Option<Result<u64>> {
    (!shared.shortcuts_paused.load(Ordering::SeqCst)).then(|| shared.start_take(raw))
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

/// The cancel shortcut works in a hands-free shortcut mode, since that is
/// when hands are off the chord, and in Hold mode when the user opted in.
pub(crate) fn cancel_from_shortcut(shared: &Shared) {
    if cancel_allowed(&lock(&shared.config)) && is_recording(shared) {
        *lock(&shared.escape_cancelled_at) = Some(Instant::now());
        shared.cancel();
    }
}

pub(crate) fn cancel_allowed(config: &UserConfig) -> bool {
    config.shortcut_mode().hands_free() || config.cancel_any_mode
}

pub(crate) fn is_x11() -> bool {
    std::env::var("XDG_SESSION_TYPE").is_ok_and(|session| session == "x11")
}

fn is_gnome() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP")
        .is_ok_and(|desktop| desktop.to_lowercase().contains("gnome"))
}

/// Refuses new shortcuts that overlap or that this session can't deliver.
/// Ones already in `previous` stay, so one can be changed at a time.
pub(crate) fn check_hotkeys(
    config: &UserConfig,
    previous: &UserConfig,
    x11: bool,
) -> Result<(), String> {
    let slots = [HotkeySlot::Dictation, HotkeySlot::Raw, HotkeySlot::Cancel];
    let new_mouse = slots.iter().any(|slot| {
        let hotkey = slot.get(config);
        hotkey != slot.get(previous) && hotkey.is_some_and(Hotkey::is_mouse)
    });
    if new_mouse && !x11 {
        return Err("Mouse buttons work only in an X11 session.".into());
    }
    config.check_hotkeys(previous, is_gnome())
}

/// Whether `hotkey` could be chosen for `slot` now, even if it already is.
pub(crate) fn check_hotkey(
    config: &UserConfig,
    slot: HotkeySlot,
    hotkey: Hotkey,
    x11: bool,
) -> Result<(), String> {
    let (mut next, mut previous) = (config.clone(), config.clone());
    slot.set(&mut next, Some(hotkey));
    if slot.get(config) == Some(hotkey) {
        slot.set(&mut previous, None);
    }
    check_hotkeys(&next, &previous, x11)
}

/// Everything held down right now, in evdev codes on both X11 and Wayland.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Down {
    /// [`hotkey::CTRL`] and the others, left or right.
    pub(crate) modifiers: u8,
    /// Keys and mouse buttons other than those modifiers.
    pub(crate) keys: BTreeSet<u16>,
}

impl Down {
    fn holds(&self, hotkey: Hotkey) -> bool {
        self.modifiers & hotkey.modifiers() == hotkey.modifiers()
            && hotkey.key().is_none_or(|key| self.keys.contains(&key))
    }

    /// Whether going from `before` to this pressed `hotkey`. With a key, that
    /// key goes down last, so letting go of Shift in Shift+F9 is not F9. No
    /// other modifiers may be held then, except those in `extra`.
    fn presses(&self, before: &Self, hotkey: Hotkey, extra: u8) -> bool {
        self.holds(hotkey)
            && match hotkey.key() {
                None => !before.holds(hotkey),
                Some(key) => {
                    !before.keys.contains(&key)
                        && self.modifiers & !(hotkey.modifiers() | extra) == 0
                }
            }
    }
}

/// Which shortcut a recorder in Settings is changing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HotkeySlot {
    Dictation,
    Raw,
    Cancel,
}

impl HotkeySlot {
    pub(crate) fn get(self, config: &UserConfig) -> Option<Hotkey> {
        match self {
            Self::Dictation => Some(config.dictation_hotkey),
            Self::Raw => config.raw_dictation_hotkey,
            Self::Cancel => Some(config.cancel_hotkey),
        }
    }

    /// `None` goes back to the default, which for raw dictation is no shortcut.
    pub(crate) fn set(self, config: &mut UserConfig, hotkey: Option<Hotkey>) {
        match self {
            Self::Dictation => config.dictation_hotkey = hotkey.unwrap_or_default(),
            Self::Raw => config.raw_dictation_hotkey = hotkey,
            Self::Cancel => config.cancel_hotkey = hotkey.unwrap_or(Hotkey::ESCAPE),
        }
    }
}

/// The row in Settings that records a shortcut. Shortcuts do nothing while
/// it listens.
pub(crate) struct HotkeyCapture {
    pub(crate) slot: HotkeySlot,
    /// The keys of the last try, shown as they go down.
    pub(crate) modifiers: u8,
    pub(crate) key: Option<u16>,
    /// They were let go. Settings saves them, or says why not and other keys
    /// try again.
    pub(crate) done: bool,
    /// Escape was pressed, which the page itself doesn't see.
    pub(crate) cancelled: bool,
    /// Two keys were down together, which no shortcut has.
    two_keys: bool,
    /// Another window has focus. Keys pressed there are not the shortcut.
    away: bool,
    /// Settings renews this while it shows the row, so a hidden window
    /// can't keep the shortcuts from working.
    seen: Instant,
}

impl HotkeyCapture {
    pub(crate) fn new(slot: HotkeySlot) -> Self {
        Self {
            slot,
            modifiers: 0,
            key: None,
            done: false,
            cancelled: false,
            two_keys: false,
            away: false,
            seen: Instant::now(),
        }
    }

    pub(crate) fn started(&self) -> bool {
        self.modifiers != 0 || self.key.is_some()
    }

    fn fresh(&self) -> bool {
        self.seen.elapsed() < Duration::from_secs(2)
    }

    /// GNOME takes focus while Super is held, so a try that began here goes on.
    pub(crate) fn live(&self) -> bool {
        self.fresh() && (!self.away || (self.started() && !self.done))
    }

    /// Call on every frame that shows the row.
    pub(crate) fn shown(&mut self, focused: bool) {
        self.away = !focused;
        if focused && !self.fresh() && !self.done {
            self.restart();
        }
        if focused || self.live() {
            self.seen = Instant::now();
        }
    }

    /// The keys of the last try, if they make a shortcut.
    pub(crate) fn hotkey(&self) -> Result<Hotkey, String> {
        if self.two_keys {
            return Err("Use one key, not two.".into());
        }
        Hotkey::new(self.modifiers, self.key)
    }

    fn restart(&mut self) {
        (self.modifiers, self.key) = (0, None);
        (self.done, self.two_keys) = (false, false);
    }

    fn update(&mut self, before: &Down, down: &Down) {
        let pressed = down.keys.difference(&before.keys).next().copied();
        let more_modifiers = down.modifiers & !before.modifiers != 0;
        if self.away && pressed.is_some() && !self.started() {
            self.restart();
            return;
        }
        if down.modifiers == 0 && pressed == Hotkey::ESCAPE.key() {
            self.cancelled = true;
            return;
        }
        if self.done && (pressed.is_some() || more_modifiers) {
            self.restart();
        }
        if self.done {
            return;
        }
        let let_go = |key| !down.keys.contains(&key);
        if pressed.is_some() && self.key.is_none_or(let_go) {
            (self.modifiers, self.key) = (down.modifiers, pressed);
            self.two_keys = down.keys.len() > 1;
        } else if pressed.is_some() {
            self.two_keys = true;
        } else if more_modifiers && self.key.is_none() {
            self.modifiers = down.modifiers;
        }
        self.done = self.started() && down.modifiers == 0 && self.key.is_none_or(let_go);
    }
}

/// Turns what is held down into takes, for both listeners.
pub(crate) struct Shortcuts {
    shared: Arc<Shared>,
    down: Down,
    /// The shortcut held now, so changing it in Settings can't strand a take.
    held: Option<Hotkey>,
    /// Whether the last press was the raw shortcut.
    raw: bool,
    latch: ChordLatch,
    presses: Presses,
    started: Option<u64>,
}

impl Shortcuts {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            down: Down::default(),
            held: None,
            raw: false,
            latch: ChordLatch::default(),
            presses: Presses::default(),
            started: None,
        }
    }

    /// Call on every change. True when it pressed a shortcut that dictates.
    pub(crate) fn update(&mut self, down: Down) -> bool {
        let before = std::mem::replace(&mut self.down, down);
        if self.held.is_none() && self.capture(&before) {
            return true;
        }
        let (dictation, raw, cancel, mode) = {
            let config = lock(&self.shared.config);
            (
                config.dictation_hotkey,
                config.raw_dictation_hotkey,
                config.cancel_hotkey,
                config.shortcut_mode(),
            )
        };
        // The dictation keys may still be held, but Alt+F4 is not F4.
        let holding = self.held.map_or(0, Hotkey::modifiers);
        if self.down.presses(&before, cancel, holding) {
            cancel_from_shortcut(&self.shared);
        }
        if let Some(hotkey) = self.held {
            if !self.down.holds(hotkey) {
                self.held = None;
                self.shared.shortcut_held.store(false, Ordering::SeqCst);
                let action = self.latch.release(Instant::now());
                self.act(action);
            }
            return false;
        }
        let pressed = [(Some(dictation), false), (raw, true)]
            .into_iter()
            .filter_map(|(hotkey, raw)| Some((hotkey?, raw)))
            .find(|(hotkey, _)| self.down.presses(&before, *hotkey, 0));
        let Some((hotkey, raw)) = pressed else {
            return false;
        };
        self.held = Some(hotkey);
        self.shared.shortcut_held.store(true, Ordering::SeqCst);
        if !press_counts(&self.shared, &mut self.latch, self.started) {
            return true;
        }
        let action = {
            let mut count = lock(&self.presses);
            let recording = is_recording(&self.shared);
            // One tap of each shortcut is not a double-tap of either. A tapped
            // take still waiting for its second tap ends as it would anyway.
            if raw != self.raw && self.latch.tapped_at.is_some() {
                if recording {
                    return true;
                }
                self.latch.tapped_at = None;
            }
            *count += 1;
            self.raw = raw;
            self.latch.press(Instant::now(), recording, mode)
        };
        self.act(action);
        true
    }

    /// Hands the change to a recorder open in Settings, if there is one.
    fn capture(&mut self, before: &Down) -> bool {
        let mut slot = lock(&self.shared.hotkey_capture);
        let Some(capture) = slot.as_mut().filter(|capture| capture.live()) else {
            return false;
        };
        capture.update(before, &self.down);
        drop(slot);
        self.shared.repaint();
        true
    }

    fn act(&mut self, action: ChordAction) {
        match action {
            ChordAction::Start => match start_from_shortcut(&self.shared, self.raw) {
                Some(Ok(id)) => self.started = Some(id),
                // Keep the last id: a late delayed stop's take still ends on release.
                Some(Err(error)) => self
                    .shared
                    .set_error(format!("start push-to-talk: {error:#}")),
                None => {}
            },
            // Only the take a shortcut started.
            ChordAction::Stop => {
                if let Some(id) = self.started.take()
                    && let Err(error) = self.shared.stop_recording_if_id(id)
                {
                    self.shared
                        .set_error(format!("stop push-to-talk: {error:#}"));
                }
            }
            // Keep the id: the delayed stop may not happen.
            ChordAction::StopLater => {
                if let Some(id) = self.started {
                    stop_unless_tapped_again(&self.shared, id, &self.presses);
                }
            }
            ChordAction::Nothing => {}
        }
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

/// Keeps mouse-button shortcuts from also reaching the app under the pointer,
/// where a thumb button goes Back and could lose what was typed. A button
/// another client grabbed stays theirs; the resulting X error is ignored and
/// the shortcut works without the grab.
fn grab_mouse_hotkeys(
    connection: &x11rb::rust_connection::RustConnection,
    root: u32,
    shared: &Shared,
    grabbed: &mut Vec<(Hotkey, u8)>,
) -> Result<()> {
    use x11rb::{
        connection::Connection as _,
        protocol::xproto::{ButtonIndex, ConnectionExt as _, EventMask, GrabMode, ModMask},
    };

    // Recorded in Settings, so its first press after saving is Mumbl's. Read
    // before the config: saving comes first, then the recorder goes.
    let recorded = lock(&shared.hotkey_capture)
        .as_ref()
        .filter(|capture| capture.done && !capture.cancelled)
        .and_then(|capture| capture.hotkey().ok());
    // Each with the modifiers that may also be held.
    let mut wanted: Vec<_> = {
        // A button that would do nothing now stays with the app.
        let recording = is_recording(shared);
        let used = !shared.shortcuts_paused.load(Ordering::SeqCst) || recording;
        let config = lock(&shared.config);
        let raw = config.raw_dictation_hotkey;
        let holding = config.dictation_hotkey.modifiers() | raw.map_or(0, Hotkey::modifiers);
        [
            used.then_some((config.dictation_hotkey, 0)),
            raw.filter(|_| used).map(|hotkey| (hotkey, 0)),
            (recording && cancel_allowed(&config)).then_some((config.cancel_hotkey, holding)),
            recorded.map(|hotkey| (hotkey, 0)),
        ]
        .into_iter()
        .flatten()
        .collect()
    };
    wanted.retain(|(hotkey, _)| hotkey.is_mouse());
    if wanted == *grabbed {
        return Ok(());
    }
    connection.ungrab_button(ButtonIndex::ANY, root, ModMask::ANY)?;
    let mask = |modifiers: u8| {
        [
            (hotkey::CTRL, ModMask::CONTROL),
            (hotkey::ALT, ModMask::M1),
            (hotkey::SHIFT, ModMask::SHIFT),
            (hotkey::SUPER, ModMask::M4),
        ]
        .into_iter()
        .filter(|(bit, _)| modifiers & bit != 0)
        .fold(0, |mask, (_, bit)| mask | u16::from(bit))
    };
    for (hotkey, extra) in &wanted {
        // Every state the shortcut accepts, also with Caps Lock and Num Lock.
        let needed = mask(hotkey.modifiers());
        let extra = mask(*extra) | u16::from(ModMask::LOCK | ModMask::M2);
        for mask in
            (0..=0xff_u16).filter(|mask| mask & needed == needed && mask & !(needed | extra) == 0)
        {
            connection.grab_button(
                false,
                root,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                x11rb::NONE,
                ButtonIndex::from(if hotkey.key() == Some(hotkey::MOUSE_4) {
                    8
                } else {
                    9
                }),
                ModMask::from(mask),
            )?;
        }
    }
    connection.flush()?;
    *grabbed = wanted;
    Ok(())
}

/// The symbols on one key in the keyboard layout in use, counted from 0. A key
/// with fewer layouts repeats them.
fn in_layout(key: &xkb::KeySymMap, layout: u8) -> &[u32] {
    let (width, layouts) = (usize::from(key.width), usize::from(key.group_info & 0xf));
    let start = usize::from(layout).checked_rem(layouts).unwrap_or(0) * width;
    key.syms.get(start..start + width).unwrap_or_default()
}

/// The evdev code [`Hotkey`] uses for each X11 keycode. Letters follow the
/// layout, as the keys Mumbl presses to paste do, and so does Escape, which
/// many people put on Caps Lock. Other keys go by position.
fn evdev_codes(keys: &[(u8, &[u32])]) -> HashMap<u8, u16> {
    const ESCAPE: u32 = 0xff1b;
    // XKB's X11 keycodes are evdev codes plus this.
    const OFFSET: u16 = 8;
    let by_symbol = |symbols: &[u32]| {
        if symbols.contains(&ESCAPE) {
            return Hotkey::ESCAPE.key();
        }
        char::from_u32(*symbols.first()?).and_then(hotkey::letter_code)
    };
    let taken: Vec<_> = keys
        .iter()
        .filter_map(|(_, symbols)| by_symbol(symbols))
        .chain(Hotkey::ESCAPE.key())
        .collect();
    keys.iter()
        .filter_map(|&(keycode, symbols)| {
            let position = u16::from(keycode).checked_sub(OFFSET);
            let code = by_symbol(symbols)
                .or_else(|| position.filter(|position| !taken.contains(position)))?;
            Some((keycode, code))
        })
        .collect()
}

/// What the keys do in the keyboard layout in use.
struct X11Keys {
    /// The keycodes of Ctrl and the others, by symbol, so Caps Lock remapped to
    /// Ctrl counts as Ctrl.
    modifiers: [(u8, Vec<u8>); 4],
    /// Caps Lock and others that neither type nor move a highlight.
    locks: Vec<u8>,
    codes: HashMap<u8, u16>,
}

impl X11Keys {
    fn read(connection: &x11rb::rust_connection::RustConnection) -> Result<Self> {
        use x11rb::protocol::xkb::{ConnectionExt as _, ID, MapPart, VMod};

        let core = ID::USE_CORE_KBD.into();
        let (all, none) = (MapPart::KEY_SYMS, MapPart::default());
        // The zeros name ranges of keys, for asking about only some of them.
        #[rustfmt::skip]
        let map = connection
            .xkb_get_map(core, all, none, 0, 0, 0, 0, 0, 0, 0, 0, VMod::default(), 0, 0, 0, 0, 0, 0)?
            .reply()
            .context("read the X11 keyboard map")?;
        let layout = connection.xkb_get_state(core)?.reply()?.group.into();
        let keys = map.map.syms_rtrn.unwrap_or_default();
        let keys: Vec<_> = (map.first_key_sym..=u8::MAX).zip(&keys).collect();
        Ok(Self::new(&keys, layout))
    }

    fn new(keys: &[(u8, &xkb::KeySymMap)], layout: u8) -> Self {
        let keys: Vec<_> = keys
            .iter()
            .map(|(keycode, key)| (*keycode, in_layout(key, layout)))
            .collect();
        let with = |wanted: &[u32]| {
            keys.iter()
                .filter(|(_, symbols)| symbols.iter().any(|symbol| wanted.contains(symbol)))
                .map(|(keycode, _)| *keycode)
                .collect()
        };
        Self {
            modifiers: [
                (hotkey::CTRL, with(&[0xffe3, 0xffe4])),
                (hotkey::ALT, with(&[0xffe9, 0xffea])),
                (hotkey::SHIFT, with(&[0xffe1, 0xffe2])),
                (hotkey::SUPER, with(&[0xffeb, 0xffec])),
            ],
            // Caps and Shift Lock, and AltGr.
            locks: with(&[0xffe5, 0xffe6, 0xfe03]),
            codes: evdev_codes(&keys),
        }
    }

    fn modifier(&self, keycode: u8) -> Option<u8> {
        let has = |(_, keycodes): &&(u8, Vec<u8>)| keycodes.contains(&keycode);
        self.modifiers.iter().find(has).map(|(bit, _)| *bit)
    }

    fn down(&self, held: &BTreeSet<u8>, buttons: &BTreeSet<u16>) -> Down {
        let mut down = Down {
            modifiers: 0,
            keys: buttons.clone(),
        };
        for &keycode in held {
            match self.modifier(keycode) {
                Some(bit) => down.modifiers |= bit,
                None => down.keys.extend(self.codes.get(&keycode)),
            }
        }
        down
    }
}

/// Waits a moment for X11 to send something.
fn wait_for_x11(connection: &x11rb::rust_connection::RustConnection) -> Result<()> {
    use std::os::fd::AsRawFd as _;
    let mut socket = libc::pollfd {
        fd: connection.stream().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `socket` is one valid pollfd, and the connection keeps it open.
    if unsafe { libc::poll(&mut socket, 1, 250) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error).context("wait for X11 input events");
        }
    }
    Ok(())
}

/// Listens for XInput2 raw key and button events and drives the shortcuts
/// from them. Releasing the left mouse button also ends a recording that was
/// started by holding the dash.
///
/// Raw events arrive regardless of which window has focus. While idle it only
/// checks a few times a second which mouse buttons it should hold. Every key
/// event still re-reads the server keymap once, so a release lost to a screen
/// lock or a grab cannot leave a shortcut stuck "held".
pub(crate) fn run_x11_input_events(shared: Arc<Shared>) -> Result<()> {
    use x11rb::{
        connection::Connection,
        protocol::{
            Event,
            xinput::{self, ConnectionExt as _, Device, EventMask, XIEventMask},
            xproto::ConnectionExt as _,
        },
    };

    const LEFT_BUTTON: u32 = 1;
    // Keys pressed with these held are shortcuts (Super+R itself, Ctrl+C),
    // which leave a highlight in place.
    const SHORTCUT_MODIFIERS: u8 = hotkey::CTRL | hotkey::ALT | hotkey::SUPER;

    let (connection, screen_number) = x11rb::connect(None).context("connect to X11")?;
    let setup = connection.setup();
    let root = setup.roots[screen_number].root;
    let mut keys = {
        use xkb::{ConnectionExt as _, EventType, ID, MapPart, SelectEventsAux, StatePart};
        let supported = connection.xkb_use_extension(1, 0)?.reply();
        if !supported.is_ok_and(|reply| reply.supported) {
            bail!("the X11 server has no keyboard (XKB) extension")
        }
        // The layout in use, or what its keys do, can change at any time.
        let state = xkb::SelectEventsAuxStateNotify {
            affect_state: StatePart::GROUP_STATE,
            state_details: StatePart::GROUP_STATE,
        };
        let maps = EventType::NEW_KEYBOARD_NOTIFY | EventType::MAP_NOTIFY;
        connection
            .xkb_select_events(
                ID::USE_CORE_KBD.into(),
                EventType::default(),
                maps,
                MapPart::KEY_SYMS,
                MapPart::KEY_SYMS,
                &SelectEventsAux::new().state_notify(state),
            )?
            .check()
            .context("watch the X11 keyboard layout")?;
        X11Keys::read(&connection)?
    };
    let hotkey = lock(&shared.config).dictation_hotkey;
    let missing = |(bit, keys): &(u8, Vec<u8>)| hotkey.modifiers() & bit != 0 && keys.is_empty();
    if keys.modifiers.iter().any(missing) {
        shared.set_error(format!(
            "This keyboard has no key for part of {}. Choose another shortcut in Settings.",
            hotkey.label()
        ));
    }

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

    let deselected_at = |time: u32| shared.last_deselect_input.store(time, Ordering::SeqCst);

    let mut shortcuts = Shortcuts::new(shared.clone());
    let mut held = BTreeSet::new();
    let mut buttons = BTreeSet::new();
    let mut queued = None;
    let mut grabbed = Vec::new();
    loop {
        grab_mouse_hotkeys(&connection, root, &shared, &mut grabbed)?;
        let next = match queued.take() {
            Some(event) => Some(event),
            None => connection
                .poll_for_event()
                .context("read X11 input events")?,
        };
        let Some(event) = next else {
            wait_for_x11(&connection)?;
            continue;
        };
        let pressed = matches!(
            event,
            Event::XinputRawKeyPress(_) | Event::XinputRawButtonPress(_) | Event::ButtonPress(_)
        );
        // While our own grab is active its button's events come as ordinary
        // ones instead of raw ones. Seeing both changes nothing twice.
        let thumb = match &event {
            Event::XinputRawButtonPress(button) | Event::XinputRawButtonRelease(button) => {
                button.detail
            }
            Event::ButtonPress(button) | Event::ButtonRelease(button) => button.detail.into(),
            _ => 0,
        };
        let thumb = match thumb {
            8 => Some(hotkey::MOUSE_4),
            9 => Some(hotkey::MOUSE_5),
            _ => None,
        };
        if let Some(code) = thumb {
            if pressed {
                buttons.insert(code);
            } else {
                buttons.remove(&code);
            }
            shortcuts.update(keys.down(&held, &buttons));
            continue;
        }
        match event {
            Event::XinputRawKeyPress(key) | Event::XinputRawKeyRelease(key) => {
                let Ok(keycode) = u8::try_from(key.detail) else {
                    continue;
                };
                if pressed {
                    held.insert(keycode);
                } else {
                    held.remove(&keycode);
                }
                // The keymap also drops keys whose release was lost to a lock
                // screen. With more events waiting it is ahead of this one and
                // could show keys together that never were.
                let keymap = connection.query_keymap()?.reply()?.keys;
                queued = connection.poll_for_event()?;
                if queued.is_none() {
                    held = (0..=u8::MAX)
                        .filter(|code| keymap[usize::from(code / 8)] & (1 << (code % 8)) != 0)
                        .collect();
                }
                let now = keys.down(&held, &buttons);
                let with = now.modifiers;
                let modifier = keys.locks.contains(&keycode) || keys.modifier(keycode).is_some();
                // Typing replaces a highlight; a shortcut or modifier keeps it.
                if !shortcuts.update(now) && pressed && !modifier && with & SHORTCUT_MODIFIERS == 0
                {
                    deselected_at(key.time);
                }
            }
            // A plain click clears a highlight.
            // Buttons 4-7 scroll, which keeps the highlight.
            Event::XinputRawButtonPress(button) if (1..=3).contains(&button.detail) => {
                deselected_at(button.time);
            }
            Event::XinputRawButtonRelease(button)
                if button.detail == LEFT_BUTTON
                    && shared.mouse_release_pending.swap(false, Ordering::SeqCst) =>
            {
                // The window may be stopping the same take for the same release.
                let id = lock(&shared.machine).id();
                if let Err(error) = shared.stop_recording_if_id(id) {
                    shared.set_error(format!("stop mouse hold-to-talk: {error:#}"));
                }
            }
            Event::XkbStateNotify(_) | Event::XkbMapNotify(_) | Event::XkbNewKeyboardNotify(_) => {
                keys = X11Keys::read(&connection)?;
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
                worker.shortcut_held.store(false, Ordering::SeqCst);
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
    fn cancel_works_in_hands_free_modes_and_hold_only_when_opted_in() {
        use mumbl_core::{ShortcutMode, UserConfig};
        let mut config = UserConfig::default();
        assert!(!cancel_allowed(&config));
        config.cancel_any_mode = true;
        assert!(cancel_allowed(&config));
        config.cancel_any_mode = false;
        for mode in ShortcutMode::ALL {
            config.set_shortcut_mode(mode);
            assert_eq!(cancel_allowed(&config), mode != ShortcutMode::Hold);
        }
        let old: UserConfig = serde_json::from_str(r#"{"model":"tiny.en"}"#).unwrap();
        assert!(!old.cancel_any_mode);
    }

    #[test]
    fn a_paused_shortcut_starts_nothing_and_leaves_no_tap_behind() {
        let shared = Arc::new(Shared::new());
        shared.shortcuts_paused.store(true, Ordering::SeqCst);
        assert!(start_from_shortcut(&shared, false).is_none());
        assert_eq!(lock(&shared.machine).phase(), SessionPhase::Idle);

        // A double-tap's first tap, then Pause: the paused press is ignored
        // and clears the tap, so pressing once after Resume doesn't start.
        let ms = |n| Instant::now() + Duration::from_millis(n);
        let mut latch = ChordLatch::default();
        let mode = ShortcutMode::DoubleTapOnly;
        assert_eq!(latch.press(ms(0), false, mode), ChordAction::Nothing);
        assert_eq!(latch.release(ms(50)), ChordAction::Nothing);
        assert!(!press_counts(&shared, &mut latch, None));
        shared.shortcuts_paused.store(false, Ordering::SeqCst);
        assert!(press_counts(&shared, &mut latch, None));
        assert_eq!(latch.press(ms(150), false, mode), ChordAction::Nothing);

        // While a take started elsewhere (dash, mumblctl) records, a paused
        // press is ignored too; only the shortcut's own take counts.
        let id = lock(&shared.machine).start().unwrap();
        shared.shortcuts_paused.store(true, Ordering::SeqCst);
        assert!(!press_counts(&shared, &mut latch, None));
        assert!(!press_counts(&shared, &mut latch, Some(id + 1)));
        assert!(press_counts(&shared, &mut latch, Some(id)));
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

    fn down(modifiers: u8, keys: &[u16]) -> Down {
        Down {
            modifiers,
            keys: keys.iter().copied().collect(),
        }
    }

    #[test]
    fn a_key_shortcut_needs_its_exact_modifiers_and_its_key_last() {
        const F9: u16 = 67;
        let plain: Hotkey = "F9".parse().unwrap();
        let shifted: Hotkey = "Shift+F9".parse().unwrap();
        let up = Down::default();
        let (shift, both, key) = (
            down(hotkey::SHIFT, &[]),
            down(hotkey::SHIFT, &[F9]),
            down(0, &[F9]),
        );
        assert!(key.presses(&up, plain, 0));
        assert!(both.presses(&shift, shifted, 0));
        assert!(!both.presses(&shift, plain, 0));
        // Letting go of Shift first leaves F9 held, which is not a press.
        assert!(!key.presses(&both, plain, 0));
        assert!(!both.holds("Ctrl+F9".parse().unwrap()));

        // The default chord starts with either modifier last, and with others held.
        let chord = Hotkey::default();
        let ctrl = down(hotkey::CTRL, &[]);
        let ctrl_super = down(hotkey::CTRL | hotkey::SUPER, &[]);
        assert!(ctrl_super.presses(&ctrl, chord, 0));
        assert!(down(hotkey::CTRL | hotkey::SUPER | hotkey::SHIFT, &[]).presses(&shift, chord, 0));
        assert!(!down(hotkey::CTRL | hotkey::SUPER, &[F9]).presses(&ctrl_super, chord, 0));

        // Cancel works while the dictation keys are still held.
        let escape = down(hotkey::CTRL | hotkey::SUPER, &[1]);
        assert!(escape.presses(&ctrl_super, Hotkey::ESCAPE, chord.modifiers()));
        // Alt+Escape and the like belong to the desktop.
        let alt_escape = down(hotkey::ALT, &[1]);
        assert!(!alt_escape.presses(&down(hotkey::ALT, &[]), Hotkey::ESCAPE, 0));
    }

    /// Default settings, whatever this computer's real ones are.
    fn idle() -> Arc<Shared> {
        let shared = Shared::new();
        *lock(&shared.config) = UserConfig::default();
        Arc::new(shared)
    }

    #[test]
    fn a_paste_waits_until_the_shortcut_is_let_go() {
        let shared = idle();
        let mut shortcuts = Shortcuts::new(shared.clone());
        let chord = Hotkey::default().modifiers();
        // A press that opens no microphone, as the one that ends a take.
        lock(&shared.config).set_shortcut_mode(ShortcutMode::DoubleTapOnly);
        assert!(shortcuts.update(down(chord, &[])));
        let paste = thread::spawn({
            let shared = shared.clone();
            move || drop(shared.begin_delivery())
        });
        thread::sleep(Duration::from_millis(200));
        assert!(!paste.is_finished());
        shortcuts.update(down(hotkey::SUPER, &[]));
        thread::sleep(Duration::from_millis(200));
        assert!(paste.is_finished());
        assert!(shared.can_paste());

        // Held for longer than a paste waits: the text is only copied.
        shortcuts.update(down(chord, &[]));
        drop(shared.begin_delivery());
        assert!(!shared.can_paste());
    }

    /// A take is already recording, so a press that starts one reports an
    /// error instead of opening the microphone.
    fn busy() -> (Arc<Shared>, u64) {
        let shared = idle();
        *lock(&shared.config) = UserConfig {
            dictation_hotkey: "Mouse 4".parse().unwrap(),
            raw_dictation_hotkey: "Ctrl+Alt+J".parse().ok(),
            cancel_hotkey: "F8".parse().unwrap(),
            cancel_any_mode: true,
            ..Default::default()
        };
        let id = lock(&shared.machine).start().unwrap();
        (shared, id)
    }

    #[test]
    fn each_configured_shortcut_does_its_own_job() {
        let (shared, _) = busy();
        let mut shortcuts = Shortcuts::new(shared.clone());
        let pressed = |shortcuts: &mut Shortcuts, modifiers, keys: &[u16]| {
            let dictates = shortcuts.update(down(modifiers, keys));
            let tried = lock(&shared.error).take().is_some();
            shortcuts.update(Down::default());
            assert_eq!(dictates, tried);
            dictates.then_some(shortcuts.raw)
        };
        assert_eq!(pressed(&mut shortcuts, 0, &[hotkey::MOUSE_4]), Some(false));
        let ctrl_alt = hotkey::CTRL | hotkey::ALT;
        assert_eq!(pressed(&mut shortcuts, ctrl_alt, &[36]), Some(true));
        // The old chord, the bare key and the other thumb button do nothing.
        let old = hotkey::CTRL | hotkey::SUPER;
        assert_eq!(pressed(&mut shortcuts, old, &[]), None);
        assert_eq!(pressed(&mut shortcuts, 0, &[36]), None);
        assert_eq!(pressed(&mut shortcuts, 0, &[hotkey::MOUSE_5]), None);
        // Escape no longer cancels; the configured key does.
        assert_eq!(pressed(&mut shortcuts, 0, &[1]), None);
        assert!(is_recording(&shared));
        assert_eq!(pressed(&mut shortcuts, 0, &[66]), None);
        assert_eq!(lock(&shared.machine).phase(), SessionPhase::Cancelled);
    }

    #[test]
    fn cancel_needs_its_own_modifiers_but_allows_the_held_shortcut() {
        const F4: u16 = 62;
        let (shared, _) = busy();
        lock(&shared.config).cancel_hotkey = "F4".parse().unwrap();
        lock(&shared.config).dictation_hotkey = Hotkey::default();
        let mut shortcuts = Shortcuts::new(shared.clone());
        // Alt+F4 closes a window.
        shortcuts.update(down(hotkey::ALT, &[]));
        shortcuts.update(down(hotkey::ALT, &[F4]));
        shortcuts.update(Down::default());
        assert!(is_recording(&shared));
        let chord = Hotkey::default().modifiers();
        shortcuts.update(down(chord, &[]));
        shortcuts.update(down(chord, &[F4]));
        assert_eq!(lock(&shared.machine).phase(), SessionPhase::Cancelled);
    }

    #[test]
    fn paused_shortcuts_only_finish_their_own_take() {
        let (shared, id) = busy();
        shared.shortcuts_paused.store(true, Ordering::SeqCst);
        let mut shortcuts = Shortcuts::new(shared.clone());
        let ctrl_alt = hotkey::CTRL | hotkey::ALT;
        for (modifiers, key) in [(0, hotkey::MOUSE_4), (ctrl_alt, 36)] {
            shortcuts.update(down(modifiers, &[key]));
            shortcuts.update(Down::default());
            assert!(lock(&shared.error).is_none());
        }
        // Tapped before the pause, so the next press ends it. This take has no
        // recorder, so the stop shows up as an error.
        shortcuts.started = Some(id);
        shortcuts.latch.latched = true;
        shortcuts.update(down(0, &[hotkey::MOUSE_4]));
        assert!(lock(&shared.error).is_some());
        assert_eq!(shortcuts.started, None);
    }

    #[test]
    fn changing_a_held_shortcut_still_ends_its_take() {
        let (shared, id) = busy();
        let mut shortcuts = Shortcuts::new(shared.clone());
        assert!(shortcuts.update(down(0, &[hotkey::MOUSE_4])));
        lock(&shared.error).take();
        shortcuts.started = Some(id);
        lock(&shared.config).dictation_hotkey = Hotkey::default();
        *lock(&shared.hotkey_capture) = Some(HotkeyCapture::new(HotkeySlot::Dictation));
        shortcuts.update(Down::default());
        // This take has no recorder, so the stop shows up as an error.
        assert!(lock(&shared.error).is_some());
        assert_eq!(shortcuts.started, None);
    }

    #[test]
    fn one_tap_of_each_shortcut_is_not_a_double_tap() {
        let shared = idle();
        *lock(&shared.config) = UserConfig {
            dictation_hotkey: "F9".parse().unwrap(),
            raw_dictation_hotkey: "F10".parse().ok(),
            ..Default::default()
        };
        lock(&shared.config).set_shortcut_mode(ShortcutMode::DoubleTapOnly);
        let mut shortcuts = Shortcuts::new(shared.clone());
        for key in [67, 68, 67] {
            assert!(shortcuts.update(down(0, &[key])));
            shortcuts.update(Down::default());
        }
        assert_eq!(lock(&shared.machine).phase(), SessionPhase::Idle);
        assert!(lock(&shared.error).is_none());
    }

    #[test]
    fn an_abandoned_recorder_gives_the_shortcuts_back() {
        let (shared, _) = busy();
        let mut shortcuts = Shortcuts::new(shared.clone());
        let mut capture = HotkeyCapture::new(HotkeySlot::Raw);
        capture.seen = Instant::now() - Duration::from_secs(3);
        *lock(&shared.hotkey_capture) = Some(capture);
        shortcuts.update(down(0, &[hotkey::MOUSE_4]));
        assert!(lock(&shared.error).is_some());
    }

    #[test]
    fn tapping_the_other_shortcut_does_not_lock_a_tapped_take() {
        let (shared, id) = busy();
        lock(&shared.config).set_shortcut_mode(ShortcutMode::HoldOrDoubleTap);
        let mut shortcuts = Shortcuts::new(shared.clone());
        shortcuts.update(down(0, &[hotkey::MOUSE_4]));
        shortcuts.started = Some(id);
        shortcuts.update(Down::default());
        lock(&shared.error).take();
        shortcuts.update(down(hotkey::CTRL | hotkey::ALT, &[36]));
        shortcuts.update(Down::default());
        thread::sleep(DOUBLE_TAP + Duration::from_millis(200));
        // The delayed stop still ran; without a recorder it reports an error.
        assert!(lock(&shared.error).is_some());
        assert!(!shortcuts.latch.latched);
    }

    #[test]
    fn mouse_shortcuts_can_be_removed_one_at_a_time_outside_x11() {
        let old = UserConfig {
            dictation_hotkey: "Mouse 4".parse().unwrap(),
            raw_dictation_hotkey: "Mouse 5".parse().ok(),
            ..Default::default()
        };
        for slot in [HotkeySlot::Dictation, HotkeySlot::Raw] {
            let mut next = old.clone();
            slot.set(&mut next, None);
            assert_eq!(check_hotkeys(&next, &old, false), Ok(()));
        }
        for x11 in [false, true] {
            let checked = check_hotkeys(&old, &UserConfig::default(), x11);
            assert_eq!(checked.is_ok(), x11);
            // Already saved, and still judged.
            let checked = check_hotkey(&old, HotkeySlot::Raw, "Mouse 5".parse().unwrap(), x11);
            assert_eq!(checked.is_ok(), x11);
        }
    }

    #[test]
    fn a_saved_clash_is_still_reported() {
        let config = UserConfig {
            raw_dictation_hotkey: Some(Hotkey::default()),
            ..Default::default()
        };
        let raw = check_hotkey(&config, HotkeySlot::Raw, Hotkey::default(), true);
        assert_eq!(raw, Err("Already used for dictation.".into()));
    }

    #[test]
    fn letters_and_escape_follow_the_x11_layout() {
        // Some Dvorak keys, with Caps Lock as Escape: physical ' (named Q
        // on a US keyboard), X (types q), V (types k), . (types v), Caps, Esc.
        let codes = |keys: &[(u8, u32)]| {
            let keys: Vec<_> = keys
                .iter()
                .map(|(keycode, symbol)| (*keycode, std::slice::from_ref(symbol)))
                .collect();
            evdev_codes(&keys)
        };
        let dvorak = codes(&[
            (24, 0x27),
            (53, 0x71),
            (55, 0x6b),
            (60, 0x76),
            (66, 0xff1b),
            (9, 0xffe5),
            (67, 0xffbe),
        ]);
        let code = |keycode| dvorak.get(&keycode).copied();
        // The key that pastes is V, wherever it is.
        assert_eq!(code(60), hotkey::letter_code('v'));
        assert_eq!(code(53), hotkey::letter_code('q'));
        // The apostrophe key must not pass for Q, nor physical Escape for Escape.
        assert_eq!(code(24), None);
        assert_eq!(code(66), Hotkey::ESCAPE.key());
        assert_eq!(code(9), None);
        assert_eq!(code(67), Some(59));
    }

    #[test]
    fn the_layout_in_use_decides_what_an_x11_key_does() {
        let key = |layouts, width: u8, syms: &[u32]| xkb::KeySymMap {
            kt_index: [0; 4],
            group_info: layouts,
            width,
            syms: syms.to_vec(),
        };
        // US, German and Russian: Z is Y in German, and right Alt is AltGr.
        let z = key(3, 2, &[0x7a, 0x5a, 0x79, 0x59, 0x6d1, 0x6f1]);
        let alt = key(2, 1, &[0xffea, 0xfe03]);
        let caps = key(1, 1, &[0xffe3]);
        let keys = [(52, &z), (108, &alt), (66, &caps)];
        let code = |layout| X11Keys::new(&keys, layout).codes.get(&52).copied();
        assert_eq!(code(0), hotkey::letter_code('z'));
        assert_eq!(code(1), hotkey::letter_code('y'));
        // No Latin letter there, so its place on a US keyboard counts.
        assert_eq!(code(2), hotkey::letter_code('z'));
        assert_eq!(X11Keys::new(&keys, 0).modifier(108), Some(hotkey::ALT));
        let german = X11Keys::new(&keys, 1);
        assert_eq!(german.modifier(108), None);
        assert_eq!(german.locks, [108]);
        // Caps Lock as Ctrl, in every layout.
        assert_eq!(german.modifier(66), Some(hotkey::CTRL));
    }

    #[test]
    fn a_recorder_shows_each_try_until_one_is_saved_or_dropped() {
        const F9: u16 = 67;
        const D: u16 = 32;
        let ctrl = hotkey::CTRL;
        let up = Down::default();
        let record = |capture: &mut HotkeyCapture, steps: &[Down]| {
            let mut before = Down::default();
            for step in steps {
                capture.update(&before, step);
                before = step.clone();
            }
            (capture.modifiers, capture.key, capture.done)
        };
        let new = || HotkeyCapture::new(HotkeySlot::Dictation);

        // Shown while held, finished once let go.
        let mut capture = new();
        let held = [down(ctrl, &[]), down(ctrl, &[D])];
        assert_eq!(record(&mut capture, &held[..1]), (ctrl, None, false));
        assert_eq!(record(&mut capture, &held), (ctrl, Some(D), false));
        capture.update(&held[1], &down(ctrl, &[]));
        assert!(!capture.done);
        capture.update(&down(ctrl, &[]), &up);
        assert!(capture.done);
        // Other keys try again, and Escape gives up.
        assert_eq!(
            record(&mut capture, &[down(0, &[F9])]),
            (0, Some(F9), false)
        );
        capture.update(&down(0, &[F9]), &up);
        capture.update(&up, &down(0, &[1]));
        assert!(capture.cancelled);
        // Also with a key held.
        let mut capture = new();
        record(&mut capture, &[down(0, &[F9]), down(0, &[1, F9])]);
        assert!(capture.cancelled);
        // With Ctrl still held, the last key counts.
        let steps = [
            down(ctrl, &[D]),
            down(ctrl, &[]),
            down(ctrl, &[F9]),
            up.clone(),
        ];
        assert_eq!(record(&mut new(), &steps), (ctrl, Some(F9), true));

        // Two keys at once are no shortcut, whichever is let go first.
        const J: u16 = 36;
        let mut capture = new();
        let steps = [
            down(ctrl, &[J]),
            down(ctrl, &[J, D]),
            down(0, &[D]),
            up.clone(),
        ];
        assert!(record(&mut capture, &steps).2);
        assert!(capture.hotkey().is_err());
        record(&mut capture, &[down(0, &[F9]), up.clone()]);
        assert_eq!(capture.hotkey(), "F9".parse());

        // Keys for another window never count.
        let mut capture = new();
        capture.shown(false);
        record(&mut capture, &[down(ctrl, &[F9])]);
        assert!(!capture.started() && !capture.live());
        // GNOME takes focus once Super is down; that try goes on.
        let mut capture = new();
        let steps = [down(hotkey::SUPER, &[]), down(hotkey::SUPER, &[J])];
        record(&mut capture, &steps[..1]);
        capture.shown(false);
        assert!(capture.live());
        record(&mut capture, &steps);
        assert_eq!(capture.hotkey(), "Super+J".parse());
        let mut capture = new();
        record(&mut capture, &held);
        capture.shown(false);
        capture.update(&held[1], &up);
        // Finished, so the shortcuts work again while that window is used.
        assert!(capture.done && !capture.live());
        capture.shown(true);
        assert!(capture.live());
    }
}
