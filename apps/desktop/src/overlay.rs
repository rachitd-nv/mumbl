//! The always-on-top dash: idle line, recording ribbon, processing pulse, and
//! error pill, plus the morph between them.

use crate::input::InputShape;
use crate::session::{Shared, lock};
use crate::settings::{SettingsCache, SettingsPage};
use eframe::{egui, emath};
use mumbl_audio::Recorder;
use mumbl_core::{IndicatorPosition, SessionPhase};
use std::{
    sync::{Arc, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};

/// The backend writes native Copy/Cut output after the UI closure returns.
/// Keep the clipboard reserved through that write, including any extra layout pass.
pub(crate) fn show_window<T>(
    shared: Arc<Shared>,
    ctx: &egui::Context,
    viewport: egui::ViewportId,
    builder: egui::ViewportBuilder,
    mut render: impl FnMut(&mut egui::Ui, egui::ViewportClass) -> T,
) -> T {
    let mut clipboard = None;
    ctx.show_viewport_immediate(viewport, builder, |ui, class| {
        if clipboard.is_none() {
            clipboard = shared.reserve_clipboard(ui);
        }
        render(ui, class)
    })
}

/// History entries shown per page in Settings.
pub(crate) const HISTORY_PAGE: usize = 30;

/// How long a real failure stays on screen before the overlay returns to idle.
pub(crate) const ERROR_DISPLAY_SECS: f32 = 3.0;

/// Duration of the finished Processing pill collapsing into the idle dash.
const PROCESSING_EXIT_SECS: f32 = 0.22;

pub(crate) struct MumblApp {
    pub(crate) shared: Arc<Shared>,
    pub(crate) replacement_from: String,
    pub(crate) replacement_to: String,
    /// Vocabulary being edited; loaded from the config on first display.
    pub(crate) vocabulary_draft: Option<String>,
    pub(crate) replacement_whole_word: bool,
    pub(crate) profile_app: String,
    pub(crate) profile_style: mumbl_core::AppStyle,
    /// Sample text and style for the Output page's cleanup preview.
    pub(crate) try_input: String,
    pub(crate) try_style: mumbl_core::AppStyle,
    pub(crate) history_query: String,
    /// Entries shown before "Show older".
    pub(crate) history_limit: usize,
    /// Clear asks for a second click within a few seconds.
    pub(crate) history_clear_armed: Option<(Instant, u64)>,
    pub(crate) history_rewrite_job: Option<crate::transforms::HistoryRewriteJob>,
    /// Completed History rewrite waiting for an active Settings copy slot to finish.
    pub(crate) pending_history_rewrite: Option<(i64, u64, u64, String)>,
    pub(crate) ollama_model_query: String,
    pub(crate) settings_open: bool,
    pub(crate) hover_left_at: Option<Instant>,
    pub(crate) hover_expanded: bool,
    pub(crate) hover_motion: crate::hover::HoverMotion,
    pub(crate) hover_buttons: [crate::hover::HoverMotion; 3],
    pub(crate) hover_label: Option<usize>,
    pub(crate) hover_label_motion: crate::hover::HoverMotion,
    pub(crate) recording_from_hover: f32,
    pub(crate) recording_close_at: f32,
    pub(crate) scratchpad_open: bool,
    pub(crate) scratchpad_focus: bool,
    pub(crate) scratchpad_text: String,
    pub(crate) scratchpad_undo: Option<String>,
    pub(crate) scratchpad_job: Option<crate::transforms::ScratchpadJob>,
    pub(crate) scratchpad_error: Option<String>,
    pub(crate) transform_menu_open: bool,
    pub(crate) transform_menu_focused: bool,
    /// The window focused when the transform menu opened, which holds any
    /// highlighted text the menu is asked to transform.
    pub(crate) transform_menu_target: Option<mumbl_platform::FocusTarget>,
    /// The take started by holding the dash, until the button is released.
    pub(crate) mouse_recording: Option<u64>,
    pub(crate) overlay_mode: OverlayMode,
    /// When `overlay_mode` last changed; drives its entrance animation.
    pub(crate) mode_since: Instant,
    /// When a finished Processing pill began collapsing into the idle dash.
    pub(crate) processing_exit: Option<Instant>,
    pub(crate) error_shown_at: Option<Instant>,
    pub(crate) wave: WaveAnimation,
    pub(crate) meter: LevelMeter,
    pub(crate) settings_page: SettingsPage,
    pub(crate) settings_cache: SettingsCache,
    pub(crate) input_shape: Option<InputShape>,
    pub(crate) monitor: Option<mumbl_platform::MonitorRect>,
    /// When the window was last asked to return to `OVERLAY_WINDOW_SIZE`.
    pub(crate) resize_requested_at: Option<Instant>,
    /// The indicator position the window was last moved for.
    pub(crate) placed: Option<IndicatorPosition>,
}

/// Duration of the idle ⇄ recording morph.
pub(crate) const WAVE_TRANSITION_SECS: f32 = 0.22;

/// Drives the idle ⇄ recording morph from a wall clock owned by the app.
///
/// egui's `animate_bool` advances by the real frame delta when the previous
/// frame requested a repaint. After the overlay has sat idle for a while, the
/// first frame after a hotkey press sees a delta of hundreds of milliseconds
/// and the whole morph completes in one step. Mouse clicks never hit this
/// because hovering keeps frames flowing. This clock resets on the toggle
/// frame and caps each step, so the morph plays the same either way.
pub(crate) struct WaveAnimation {
    pub(crate) target: bool,
    /// Linear progress 0..=1 before easing.
    pub(crate) value: f32,
    pub(crate) last_tick: Instant,
}

impl WaveAnimation {
    /// Longest single step; frames slower than this animate in slow motion
    /// instead of skipping ahead.
    pub(crate) const MAX_STEP_SECS: f32 = 1.0 / 20.0;

    pub(crate) fn new() -> Self {
        Self {
            target: false,
            value: 0.0,
            last_tick: Instant::now(),
        }
    }

    /// Advances towards `target` and returns the eased progress.
    pub(crate) fn tick(&mut self, target: bool) -> f32 {
        let now = Instant::now();
        let mut dt = now.duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        if target != self.target {
            self.target = target;
            dt = 0.0;
        }
        let step = dt.min(Self::MAX_STEP_SECS) / WAVE_TRANSITION_SECS;
        self.value = if target {
            (self.value + step).min(1.0)
        } else {
            (self.value - step).max(0.0)
        };
        if target {
            emath::easing::cubic_in_out(self.value)
        } else {
            1.0 - emath::easing::cubic_in_out(1.0 - self.value)
        }
    }

    pub(crate) fn in_progress(&self) -> bool {
        0.0 < self.value && self.value < 1.0
    }
}

/// Envelope follower behind the recording meter.
///
/// The ribbon's shape is a fixed, slowly drifting profile; this only decides
/// how thick it is. Loudness follows a short attack and a longer release so
/// the ribbon swells and settles like breath instead of snapping like a VU
/// meter; the ribbon's tips are tinted amber while clipping.
pub(crate) struct LevelMeter {
    /// Envelope-followed loudness in 0..=1.
    pub(crate) smoothed: f32,
    /// Accumulated drift phase of the ribbon profile, advanced faster while
    /// the smoothed loudness is high.
    pub(crate) phase: f32,
    /// Recent loudness ceiling used to normalise the display, so speech
    /// reaches the top of the ribbon regardless of microphone gain. Kept
    /// across recordings so a fresh session does not start at the floor.
    pub(crate) ceiling: f32,
    /// When the current recording started; the first moments are gated.
    pub(crate) started: Instant,
    pub(crate) last_tick: Instant,
    /// Until when the ribbon shows the clipping tint.
    pub(crate) clipping_until: Option<Instant>,
    pub(crate) active: bool,
}

impl LevelMeter {
    /// Time for the displayed level to rise by about two thirds. Short enough
    /// that each syllable lands on screen as you say it.
    pub(crate) const ATTACK_SECS: f32 = 0.05;
    /// Time for the displayed level to fall by about two thirds.
    pub(crate) const RELEASE_SECS: f32 = 0.25;
    /// Drift speed of the ribbon's profile in radians per second at silence
    /// and the extra speed added at full loudness, so the shape stirs when
    /// you speak and settles when you pause.
    pub(crate) const DRIFT_IDLE: f32 = 1.6;
    pub(crate) const DRIFT_VOICE: f32 = 9.0;
    /// The display ceiling never drops below this, so room noise and quiet
    /// hums cannot be stretched to full scale.
    pub(crate) const CEILING_MIN: f32 = 0.7;
    /// The ceiling follows louder passages with this time constant instead of
    /// jumping, so a key click or a cough does not become the new full scale;
    /// only sound that lasts does.
    pub(crate) const CEILING_ATTACK_SECS: f32 = 0.3;
    /// The audio crate already blanks the meter for the first 150 ms of
    /// captured audio (the stream's start-up burst). This wall-clock gate
    /// covers the remaining case: the audible Super+Ctrl key click or mouse
    /// button, which lands a moment after capture opens. Input is muted for
    /// `GATE_MUTE_SECS` and then fades in over `GATE_FADE_SECS`.
    pub(crate) const GATE_MUTE_SECS: f32 = 0.15;
    pub(crate) const GATE_FADE_SECS: f32 = 0.25;
    /// Time for the ceiling to relax two thirds of the way back toward
    /// `CEILING_MIN` after a loud passage.
    pub(crate) const CEILING_RELEASE_SECS: f32 = 4.0;
    /// Peak at or above this is treated as clipping.
    pub(crate) const CLIP_PEAK: f32 = 0.95;
    pub(crate) const CLIP_HOLD: Duration = Duration::from_millis(400);

    pub(crate) fn new() -> Self {
        Self {
            smoothed: 0.0,
            phase: 0.0,
            ceiling: Self::CEILING_MIN,
            started: Instant::now(),
            last_tick: Instant::now(),
            clipping_until: None,
            active: false,
        }
    }

    /// Marks the end of a recording so the next one starts from silence.
    pub(crate) fn finish(&mut self) {
        self.active = false;
    }

    /// Feeds the latest loudness and peak and returns the display energy in
    /// 0..=1: the smoothed loudness normalised by a slowly relaxing ceiling
    /// (an automatic gain), then lifted so mid-level speech already shows.
    pub(crate) fn feed(&mut self, loudness: f32, peak: f32) -> f32 {
        let now = Instant::now();
        if !self.active {
            // New recording: start from silence but keep the learned ceiling
            // and the drift phase, so the ribbon picks up where it left off.
            self.smoothed = 0.0;
            self.clipping_until = None;
            self.started = now;
            self.last_tick = now;
            self.active = true;
        }
        let dt = now.duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        let age = now.duration_since(self.started).as_secs_f32();
        let gate = ((age - Self::GATE_MUTE_SECS) / Self::GATE_FADE_SECS).clamp(0.0, 1.0);
        let gate = gate * gate * (3.0 - 2.0 * gate);
        let loudness = loudness * gate;
        let peak = peak * gate;
        if peak >= Self::CLIP_PEAK {
            self.clipping_until = Some(now + Self::CLIP_HOLD);
        }
        // Exponential attack and release tied to wall time.
        let tau = if loudness >= self.smoothed {
            Self::ATTACK_SECS
        } else {
            Self::RELEASE_SECS
        };
        let keep = (-dt / tau).exp();
        self.smoothed = loudness + (self.smoothed - loudness) * keep;
        // Automatic gain: the ceiling jumps up to any louder passage and then
        // relaxes slowly, so the ribbon uses its full range for *your* voice
        // at *your* microphone gain rather than an absolute dBFS scale.
        if self.smoothed > self.ceiling {
            let follow = 1.0 - (-dt / Self::CEILING_ATTACK_SECS).exp();
            self.ceiling += (self.smoothed - self.ceiling) * follow;
        } else {
            let relax = (-dt / Self::CEILING_RELEASE_SECS).exp();
            self.ceiling = Self::CEILING_MIN + (self.ceiling - Self::CEILING_MIN) * relax;
        }
        let energy = (self.smoothed / self.ceiling).clamp(0.0, 1.0).powf(0.8);
        self.phase += dt * (Self::DRIFT_IDLE + Self::DRIFT_VOICE * energy);
        energy
    }

    pub(crate) fn phase(&self) -> f32 {
        self.phase
    }

    pub(crate) fn clipping(&self) -> bool {
        self.clipping_until
            .is_some_and(|until| Instant::now() < until)
    }
}

/// A fixed footprint for the recording pill, hover controls and their labels.
/// State changes never resize or move the native window, avoiding flicker and
/// clipping at the start of a morph.
// The extra transparent space above the controls holds hover labels. The
// bottom 54 points retain the original dash/recording position.
pub(crate) const OVERLAY_WINDOW_SIZE: [f32; 2] = [196.0, 94.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayMode {
    Idle,
    Recording,
    Processing,
    Error,
    /// A short message, such as the outcome of transforming highlighted text.
    Notice,
}

impl OverlayMode {
    pub(crate) fn from_phase(phase: SessionPhase) -> Self {
        match phase {
            SessionPhase::Recording => Self::Recording,
            SessionPhase::Finalizing | SessionPhase::Transcribing | SessionPhase::Transforming => {
                Self::Processing
            }
            SessionPhase::Error => Self::Error,
            _ => Self::Idle,
        }
    }

    pub(crate) fn size(self) -> egui::Vec2 {
        match self {
            Self::Idle => egui::vec2(72.0, 22.0),
            Self::Recording => egui::vec2(116.0, 40.0),
            Self::Processing => egui::vec2(112.0, 42.0),
            Self::Error => egui::vec2(148.0, 44.0),
            Self::Notice => egui::vec2(192.0, 44.0),
        }
    }
}

/// Caps back-to-back frames at about 60 a second. Vsync is off (see
/// `main`), so without this a running animation would redraw as fast as the
/// GPU allows; idle frames are never delayed.
// shortcut: assumes a 60 Hz display; read the monitor's refresh rate if
// faster displays need more.
fn pace_frame() {
    use std::cell::Cell;
    use std::time::{Duration, Instant};
    const FRAME: Duration = Duration::from_micros(16_667);
    thread_local!(static LAST: Cell<Option<Instant>> = const { Cell::new(None) });
    LAST.with(|last| {
        if let Some(previous) = last.get() {
            let elapsed = previous.elapsed();
            if elapsed < FRAME {
                std::thread::sleep(FRAME - elapsed);
            }
        }
        last.set(Some(Instant::now()));
    });
}

impl eframe::App for MumblApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        pace_frame();
        let ctx = ui.ctx().clone();
        if self
            .shared
            .show_settings_requested
            .swap(false, Ordering::SeqCst)
        {
            self.open_settings(&ctx);
            if self
                .shared
                .show_setup_requested
                .swap(false, Ordering::SeqCst)
            {
                self.navigate(SettingsPage::Setup);
                // `mumblctl setup` always starts the onboarding from the top.
                self.settings_cache.onboarding = None;
            }
        }
        if ctx.input(|input| input.pointer.button_released(egui::PointerButton::Primary))
            && let Some(id) = self.mouse_recording.take()
            && let Err(error) = self.shared.stop_recording_if_id(id)
        {
            self.shared.set_error(format!("{error:#}"));
        }
        if lock(&self.shared.machine).phase() == SessionPhase::Recording {
            if lock(&self.shared.recorder).as_ref().is_some_and(|r| {
                r.elapsed() >= Duration::from_secs(mumbl_core::MAX_RECORDING_SECONDS)
            }) && let Err(error) = self.shared.stop_recording()
            {
                self.shared.set_error(format!("{error:#}"));
            }
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        let mut phase = lock(&self.shared.machine).phase();
        if phase == SessionPhase::Error {
            // Errors are transient: show the banner briefly, then go back to idle so
            // the overlay never gets stuck on "Dictation failed".
            let shown_at = *self.error_shown_at.get_or_insert_with(Instant::now);
            let remaining =
                Duration::from_secs_f32(ERROR_DISPLAY_SECS).saturating_sub(shown_at.elapsed());
            if remaining.is_zero() {
                let mut machine = lock(&self.shared.machine);
                machine.dismiss_error();
                phase = machine.phase();
                self.error_shown_at = None;
            } else {
                ctx.request_repaint_after(remaining);
            }
        } else {
            self.error_shown_at = None;
        }
        let mut target_mode = OverlayMode::from_phase(phase);
        if matches!(phase, SessionPhase::Finalizing | SessionPhase::Transcribing)
            && self.shared.silent_take.load(Ordering::SeqCst)
        {
            // Nothing was said: fold the waveform straight into the dash instead
            // of flashing a Processing pill for the worker's empty answer.
            target_mode = OverlayMode::Idle;
        }
        if target_mode == OverlayMode::Idle {
            if self.shared.selection_busy.load(Ordering::SeqCst) {
                target_mode = OverlayMode::Processing;
            } else if let Some(until) = lock(&self.shared.selection_note).as_ref().map(|n| n.until)
            {
                let left = until.saturating_duration_since(Instant::now());
                if !left.is_zero() {
                    target_mode = OverlayMode::Notice;
                    ctx.request_repaint_after(left);
                }
            }
        }
        if target_mode == OverlayMode::Recording && !self.wave.target {
            self.recording_from_hover = self.hover_motion.value;
        } else if target_mode != OverlayMode::Recording && self.wave.target {
            self.recording_close_at = emath::easing::cubic_in_out(self.wave.value);
        }
        // 0.0 = idle dash, 1.0 = full waveform pill.
        let wave_progress = self.wave.tick(target_mode == OverlayMode::Recording);
        if self.wave.in_progress() {
            ctx.request_repaint();
        }
        if std::env::var_os("MUMBL_DEBUG_ANIM").is_some() {
            let (time, dt) = ctx.input(|input| (input.time, input.unstable_dt));
            eprintln!(
                "anim t={time:.3} dt={:.1}ms phase={phase:?} progress={wave_progress:.3}",
                dt * 1000.0
            );
        }
        // Keep the larger recording window around until the waveform has fully
        // collapsed back into the dash, so the exit morph has room to play.
        let collapsing = target_mode == OverlayMode::Idle
            && self.overlay_mode == OverlayMode::Processing
            && self
                .processing_exit
                .get_or_insert_with(Instant::now)
                .elapsed()
                .as_secs_f32()
                < PROCESSING_EXIT_SECS;
        if !collapsing {
            self.processing_exit = None;
        }
        let mode = if target_mode == OverlayMode::Idle
            && self.overlay_mode == OverlayMode::Recording
            && wave_progress > 0.01
        {
            OverlayMode::Recording
        } else if collapsing {
            ctx.request_repaint();
            OverlayMode::Processing
        } else {
            target_mode
        };
        if mode != self.overlay_mode {
            self.set_overlay_mode(&ctx, mode);
        }
        let position = lock(&self.shared.config).indicator_position;
        if self.placed != Some(position) {
            self.placed = Some(position);
            self.place_window(Duration::ZERO);
        }
        self.enforce_window_size(ui);
        if self.shared.onboarding_active.load(Ordering::SeqCst) {
            // The onboarding draws its own dash; the real one appears once it
            // is done. Leave only a 1-pixel input region so clicks pass through.
            if let Some(shape) = &mut self.input_shape {
                shape.apply(egui::Rect::ZERO, ctx.pixels_per_point());
            }
        } else {
            self.overlay_ui(ui, wave_progress);
            self.transform_menu_ui(&ctx);
        }
        self.scratchpad_ui(&ctx);
        if !self.settings_open {
            return;
        }
        let settings_viewport = egui::ViewportId::from_hash_of("mumbl-settings");
        let close_settings = show_window(
            self.shared.clone(),
            &ctx,
            settings_viewport,
            crate::settings::settings_viewport(),
            |ui, _class| {
                if ui.input(|input| input.viewport().close_requested()) {
                    ctx.send_viewport_cmd_to(settings_viewport, egui::ViewportCommand::CancelClose);
                    return true;
                }
                self.settings_ui(ui, &ctx, phase);
                false
            },
        );
        if close_settings {
            self.close_settings();
            ctx.request_repaint();
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // The tray's Quit, unlike the one in Settings, closes without saving it.
        self.flush_vocabulary();
        self.scratchpad_job = None;
        self.history_rewrite_job = None;
        self.shared.cancel();
        // Synchronously, waiting for a restore cancel started: the process
        // is about to exit.
        self.shared.restore_playback(None);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }
}

impl MumblApp {
    pub(crate) fn overlay_ui(&mut self, ui: &mut egui::Ui, wave_progress: f32) {
        let window = ui.max_rect();
        let rect = egui::Rect::from_min_max(
            egui::pos2(window.left(), window.bottom() - 54.0),
            window.max,
        );
        if self.hover_toolbar(ui, rect, wave_progress) {
            return;
        }
        // Only the visible pill reacts to the pointer; the transparent margin of
        // the fixed-size window is inert.
        let visual = egui::Rect::from_center_size(rect.center(), self.overlay_mode.size());
        if let Some(shape) = &mut self.input_shape {
            shape.apply(visual, ui.ctx().pixels_per_point());
        }
        let response = ui.interact(
            visual,
            ui.id().with("mumbl-overlay"),
            egui::Sense::click_and_drag(),
        );
        if response.hovered()
            && ui.input(|input| input.pointer.button_pressed(egui::PointerButton::Secondary))
        {
            self.open_settings(ui.ctx());
        }
        if response.hovered()
            && !matches!(
                self.overlay_mode,
                OverlayMode::Processing | OverlayMode::Notice
            )
        {
            self.handle_mic_press(ui);
        }
        let painter = ui.painter();
        match self.overlay_mode {
            OverlayMode::Idle => {
                let color = self.idle_dash_color();
                let dash = egui::Rect::from_center_size(rect.center(), egui::vec2(36.0, 5.0));
                painter.rect_filled(dash, egui::CornerRadius::same(3), color);
                if response.hovered() {
                    painter.rect_stroke(
                        visual.shrink(2.0),
                        egui::CornerRadius::same(10),
                        egui::Stroke::new(1.0, egui::Color32::from_gray(80)),
                        egui::StrokeKind::Inside,
                    );
                }
            }
            OverlayMode::Recording => {
                let t = wave_progress.clamp(0.0, 1.0);
                // The pill grows out of the idle dash footprint and fades in.
                let full = visual.shrink(2.0);
                let from_hover = self.recording_hover_origin(t);
                let pill_size = egui::vec2(
                    emath::lerp(emath::lerp(44.0..=88.0, from_hover)..=full.width(), t),
                    emath::lerp(emath::lerp(9.0..=40.0, from_hover)..=full.height(), t),
                );
                let pill = egui::Rect::from_center_size(rect.center(), pill_size);
                let radius = (pill_size.y / 2.0).min(24.0) as u8;
                painter.rect_filled(
                    pill,
                    egui::CornerRadius::same(radius),
                    crate::hover::PILL.gamma_multiply(t),
                );
                Self::paint_pill_border(painter, pill, radius, t);
                let recorder = lock(&self.shared.recorder);
                let level = recorder.as_ref().map(Recorder::level).unwrap_or(0.0);
                let loudness = recorder.as_ref().map(Recorder::loudness).unwrap_or(0.0);
                let elapsed = recorder
                    .as_ref()
                    .map(|recording| recording.elapsed().as_secs_f32())
                    .unwrap_or(0.0);
                drop(recorder);
                // `MUMBL_DEBUG_LOUDNESS=0.8` pins the meter for screenshots;
                // `MUMBL_DEBUG_LOUDNESS=demo` plays speech-like syllables.
                let loudness = match std::env::var("MUMBL_DEBUG_LOUDNESS").ok().as_deref() {
                    Some("demo") => {
                        let syllable = (elapsed * 7.0).sin().max(0.0).powf(0.6);
                        let phrase = ((elapsed * 0.9).sin() * 0.5 + 0.5).powf(0.4);
                        (0.15 + 0.75 * syllable * phrase).clamp(0.0, 1.0)
                    }
                    Some(value) => value
                        .parse::<f32>()
                        .map_or(loudness, |value| value.clamp(0.0, 1.0)),
                    None => loudness,
                };
                let energy = self.meter.feed(loudness, level);
                if std::env::var_os("MUMBL_DEBUG_ANIM").is_some() {
                    eprintln!("meter loudness={loudness:.2} peak={level:.2} energy={energy:.2}");
                }
                self.paint_waveform(painter, rect, pill, energy, elapsed, t);
                if let Some(text) = self.shared.live_text() {
                    paint_live_text(painter, visual, window.width(), &text, t);
                }
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
            OverlayMode::Processing => {
                let enter = emath::easing::cubic_out((self.mode_age() / 0.18).min(1.0));
                // Once the work is done the pill shrinks into the idle dash,
                // taking on its colour, so the two read as one object.
                let exit = self.processing_exit.map_or(0.0, |since| {
                    emath::easing::cubic_in_out(
                        (since.elapsed().as_secs_f32() / PROCESSING_EXIT_SECS).min(1.0),
                    )
                });
                let full = visual.shrink(2.0).size() * emath::lerp(0.9..=1.0, enter);
                let size = full + (egui::vec2(36.0, 5.0) - full) * exit;
                let pill = egui::Rect::from_center_size(rect.center(), size);
                let radius = (size.y / 2.0).min(20.0) as u8;
                painter.rect_filled(
                    pill,
                    egui::CornerRadius::same(radius),
                    crate::hover::PILL
                        .lerp_to_gamma(self.idle_dash_color(), exit)
                        .gamma_multiply(enter),
                );
                Self::paint_pill_border(painter, pill, radius, enter * (1.0 - exit));
                let enter = enter * (1.0 - (exit * 2.0).min(1.0));
                let time = ui.input(|input| input.time) as f32;
                for index in 0..3 {
                    let lift = processing_dot_lift(time, index);
                    let center =
                        rect.center() + egui::vec2((index as f32 - 1.0) * 14.0, 2.0 - lift * 6.0);
                    let color = crate::palette::BRAND_TEXT
                        .lerp_to_gamma(crate::palette::BRAND_HIGHLIGHT, lift)
                        .gamma_multiply((0.4 + 0.6 * lift) * enter);
                    painter.circle_filled(center, 3.4 + lift * 0.8, color);
                }
                ui.ctx().request_repaint_after(Duration::from_millis(16));
            }
            OverlayMode::Error => {
                let shown = self
                    .error_shown_at
                    .map_or(0.0, |at| at.elapsed().as_secs_f32());
                self.paint_alert(
                    ui,
                    rect,
                    visual,
                    "Dictation failed",
                    true,
                    ERROR_DISPLAY_SECS - shown,
                );
            }
            OverlayMode::Notice => {
                let note = lock(&self.shared.selection_note).clone();
                let failed = note.as_ref().is_some_and(|n| n.failed);
                let remaining = note.as_ref().map_or(0.0, |n| {
                    n.until
                        .saturating_duration_since(Instant::now())
                        .as_secs_f32()
                });
                let text = note.map_or_else(String::new, |n| n.text);
                self.paint_alert(ui, rect, visual, &text, failed, remaining);
            }
        }
    }

    fn idle_dash_color(&self) -> egui::Color32 {
        let ready = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
        let expected_wayland_limit =
            std::env::var("XDG_SESSION_TYPE").ok().as_deref() == Some("wayland");
        if ready || expected_wayland_limit {
            egui::Color32::from_rgba_unmultiplied(196, 201, 210, 210)
        } else {
            egui::Color32::from_rgb(235, 91, 91)
        }
    }

    fn mode_age(&self) -> f32 {
        self.mode_since.elapsed().as_secs_f32()
    }

    /// An error or transform-outcome pill: it pops in, a failure shakes its
    /// content once ("no"), a success draws a check, and both fade out over
    /// their last moments on screen.
    fn paint_alert(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        visual: egui::Rect,
        text: &str,
        failed: bool,
        remaining: f32,
    ) {
        let painter = ui.painter();
        let age = self.mode_age();
        let pop = emath::easing::back_out((age / 0.32).min(1.0));
        let alpha = emath::easing::cubic_out((age / 0.16).min(1.0))
            * emath::easing::cubic_out((remaining / 0.22).clamp(0.0, 1.0));
        let pill = egui::Rect::from_center_size(
            rect.center(),
            visual.shrink(2.0).size() * emath::lerp(0.86..=1.0, pop),
        );
        let (fill, ink) = if failed {
            (
                egui::Color32::from_rgba_unmultiplied(47, 25, 29, 248),
                egui::Color32::from_rgb(255, 145, 145),
            )
        } else {
            (
                egui::Color32::from_rgba_unmultiplied(23, 24, 29, 248),
                crate::palette::BRAND_TEXT,
            )
        };
        painter.rect_filled(
            pill,
            egui::CornerRadius::same(20),
            fill.gamma_multiply(alpha),
        );
        Self::paint_pill_border(painter, pill, 20, alpha);
        let ink = ink.gamma_multiply(alpha);
        let galley = painter.layout_no_wrap(
            text.to_owned(),
            egui::FontId::new(13.0, crate::fonts::semibold()),
            ink,
        );
        let icon = 15.0;
        let gap = 7.0;
        // Long notes keep the whole pill for their text.
        let with_icon = icon + gap + galley.size().x <= visual.width() - 20.0;
        let group = galley.size().x + if with_icon { icon + gap } else { 0.0 };
        let shake = if failed { alert_shake(age) } else { 0.0 };
        let left = rect.center().x - group / 2.0 + shake;
        if with_icon {
            let disc = egui::pos2(left + icon / 2.0, rect.center().y);
            painter.circle_filled(disc, icon / 2.0, ink);
            let mark = fill.gamma_multiply(alpha);
            if failed {
                painter.line_segment(
                    [disc + egui::vec2(0.0, -3.8), disc + egui::vec2(0.0, 0.9)],
                    egui::Stroke::new(2.0, mark),
                );
                painter.circle_filled(disc + egui::vec2(0.0, 3.8), 1.15, mark);
            } else {
                // The check draws itself once the pill has landed.
                let draw = emath::easing::cubic_out(((age - 0.12) / 0.26).clamp(0.0, 1.0));
                let points = [
                    disc + egui::vec2(-3.6, 0.2),
                    disc + egui::vec2(-1.0, 2.7),
                    disc + egui::vec2(3.8, -2.6),
                ];
                let first = points[0].distance(points[1]);
                let total = first + points[1].distance(points[2]);
                let reach = draw * total;
                let stroke = egui::Stroke::new(2.0, mark);
                if reach > 0.0 {
                    let end = points[0].lerp(points[1], (reach / first).min(1.0));
                    painter.line_segment([points[0], end], stroke);
                }
                if reach > first {
                    let end = points[1].lerp(points[2], (reach - first) / (total - first));
                    painter.line_segment([points[1], end], stroke);
                }
            }
        }
        painter.galley(
            egui::pos2(
                left + group - galley.size().x,
                rect.center().y - galley.size().y / 2.0,
            ),
            galley,
            ink,
        );
        if age < 0.6 || remaining < 0.25 {
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
    }

    /// `t` is the morph progress: at 0 the ribbon is the idle dash (36×5,
    /// idle grey); at 1 it spans the pill in blue-violet.
    /// `energy` is the smoothed loudness in 0..=1 and sets how far the
    /// ribbon swells; its shape is a fixed profile that drifts slowly so it
    /// stays alive without scrolling.
    pub(crate) fn paint_waveform(
        &self,
        painter: &egui::Painter,
        rect: egui::Rect,
        pill: egui::Rect,
        energy: f32,
        elapsed: f32,
        t: f32,
    ) {
        // A recording started from hover fades in over its microphone instead
        // of immediately placing the opaque idle dash across the icon.
        let opacity = 1.0 - self.recording_hover_origin(t) * (1.0 - t);
        paint_ribbon(
            painter,
            rect,
            pill,
            energy,
            elapsed,
            t,
            &self.meter,
            opacity,
            1.0,
        );
    }

    /// Hairline inside the pill edge so the capsule reads on both dark
    /// wallpapers (where the fill nearly vanishes) and light ones (where it
    /// would otherwise be a hard black slab).
    ///
    /// The line is exactly one device pixel wide and centred on pixel centres,
    /// so on fractional scales (1.25, 1.5) it stays crisp instead of smearing
    /// across two pixels.
    pub(crate) fn paint_pill_border(
        painter: &egui::Painter,
        pill: egui::Rect,
        radius: u8,
        alpha: f32,
    ) {
        let px = 1.0 / painter.pixels_per_point();
        let snapped = egui::Rect::from_min_max(
            egui::pos2(
                painter.round_to_pixel_center(pill.min.x),
                painter.round_to_pixel_center(pill.min.y),
            ),
            egui::pos2(
                painter.round_to_pixel_center(pill.max.x - px),
                painter.round_to_pixel_center(pill.max.y - px),
            ),
        );
        painter.rect_stroke(
            snapped,
            egui::CornerRadius::same(radius),
            egui::Stroke::new(px, egui::Color32::WHITE.gamma_multiply(0.08 * alpha)),
            egui::StrokeKind::Middle,
        );
    }

    pub(crate) fn open_settings(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            self.navigate(SettingsPage::Dictation);
            self.settings_open = true;
        } else {
            let viewport = egui::ViewportId::from_hash_of("mumbl-settings");
            ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Focus);
        }
        ctx.request_repaint();
    }

    fn recording_hover_origin(&self, progress: f32) -> f32 {
        let closing = if self.wave.target {
            1.0
        } else {
            (progress / self.recording_close_at.max(0.001)).clamp(0.0, 1.0)
        };
        self.recording_from_hover * closing
    }

    pub(crate) fn set_overlay_mode(&mut self, ctx: &egui::Context, mode: OverlayMode) {
        if self.overlay_mode == OverlayMode::Recording && mode != OverlayMode::Recording {
            self.meter.finish();
        }
        self.overlay_mode = mode;
        self.mode_since = Instant::now();
        ctx.request_repaint();
    }

    /// The window is created at the X11 scale factor winit sees at startup. On
    /// GNOME that can be the DPI computed from the panel's physical size before
    /// `Xft.dpi` is published, so the window ends up larger than
    /// `OVERLAY_WINDOW_SIZE` once egui settles on the real scale. Ask for the
    /// intended size again (and re-centre) whenever the two disagree.
    pub(crate) fn enforce_window_size(&mut self, ui: &egui::Ui) {
        let actual = ui.max_rect().size();
        let wanted = egui::vec2(OVERLAY_WINDOW_SIZE[0], OVERLAY_WINDOW_SIZE[1]);
        if (actual - wanted).abs().max_elem() < 1.0 {
            self.resize_requested_at = None;
            return;
        }
        if self
            .resize_requested_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.resize_requested_at = Some(Instant::now());
        let ctx = ui.ctx();
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(wanted));
        ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(wanted));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(wanted));
        self.place_window(Duration::from_millis(150));
        ctx.request_repaint_after(Duration::from_millis(200));
    }

    fn place_window(&self, delay: Duration) {
        if let Some(monitor) = self.monitor {
            let shared = self.shared.clone();
            thread::spawn(move || {
                thread::sleep(delay);
                // One move at a time, each reading the setting as it starts, so a
                // late move never undoes a newer choice.
                static PLACING: std::sync::Mutex<()> = std::sync::Mutex::new(());
                let _placing = lock(&PLACING);
                let top = lock(&shared.config).indicator_position == IndicatorPosition::Top;
                mumbl_platform::position_overlay(monitor, top);
            });
        }
    }
}

/// Live words in a bubble just above the recording pill, at most two wrapped
/// lines so it fits the window; older words drop off the front.
fn paint_live_text(
    painter: &egui::Painter,
    visual: egui::Rect,
    width: f32,
    text: &str,
    alpha: f32,
) {
    let color = crate::palette::BRAND_TEXT.gamma_multiply(alpha);
    let layout =
        |text: String| painter.layout(text, egui::FontId::proportional(12.0), color, width - 16.0);
    let mut galley = layout(text.to_owned());
    if galley.rows.len() > 2 {
        let skip: usize = galley.rows[..galley.rows.len() - 2]
            .iter()
            .map(|row| row.char_count_including_newline().0)
            .sum();
        galley = layout(text.chars().skip(skip).collect());
    }
    let size = galley.size() + egui::vec2(12.0, 6.0);
    let bubble = egui::Rect::from_center_size(
        egui::pos2(visual.center().x, visual.top() - size.y / 2.0),
        size,
    );
    painter.rect_filled(
        bubble,
        egui::CornerRadius::same(8),
        crate::hover::PILL.gamma_multiply(alpha),
    );
    MumblApp::paint_pill_border(painter, bubble, 8, alpha);
    painter.galley(bubble.min + egui::vec2(6.0, 3.0), galley, color);
}

/// How far processing dot `index` is lifted at `time` seconds, in 0..=1.
/// The dots rise one after another, then all rest briefly, like a typing
/// indicator, so the motion reads as "working" rather than as a blink.
pub(crate) fn processing_dot_lift(time: f32, index: usize) -> f32 {
    const CYCLE: f32 = 1.2;
    const RISE: f32 = 0.5;
    let phase = (time - index as f32 * 0.16).rem_euclid(CYCLE);
    if phase < RISE {
        (phase / RISE * std::f32::consts::PI).sin()
    } else {
        0.0
    }
}

/// Horizontal offset of a failed alert's content: a quick damped
/// side-to-side shake that settles within half a second.
pub(crate) fn alert_shake(age: f32) -> f32 {
    let t = ((age - 0.08) / 0.42).clamp(0.0, 1.0);
    3.5 * (t * std::f32::consts::TAU * 3.0).sin() * (1.0 - t).powi(2)
}

/// The recording ribbon, at any size: the overlay pill and the onboarding's
/// hero dash draw the same shape from their own meters.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_ribbon(
    painter: &egui::Painter,
    rect: egui::Rect,
    pill: egui::Rect,
    energy: f32,
    elapsed: f32,
    t: f32,
    meter: &LevelMeter,
    opacity: f32,
    // How much a layer transform enlarges the ribbon. Its mesh is built by
    // hand, so the edge feather and point spacing shrink to match and stay
    // one device pixel when enlarged.
    zoom: f32,
) {
    // The ribbon is the only recording indicator: no record dot, so red
    // never competes with the ribbon and the pill can hug the content.
    let margin = 12.0;
    // Full-size band spans the pill between the margins; it grows out of
    // the 36-point idle dash, staying centred throughout.
    let full_width = (pill.width() - 2.0 * margin).max(36.0);
    let band_width = emath::lerp(36.0..=full_width, t);
    let left = rect.center().x - band_width / 2.0;
    let center_y = rect.center().y;
    // Maximum half-thickness: loud speech reaches a little under half the
    // pill's height. Any more and the ribbon stops being a ribbon and
    // becomes a slab with wavy edges.
    let amplitude = (pill.height() * 0.22).max(2.5) * t;
    // Both ends taper to a point over this distance; before that the
    // ribbon holds at least its minimum thickness, so it reads as an
    // envelope with two matching ends rather than a comet. The taper
    // lengthens as the ribbon thickens so loud frames end in a lens, not
    // a blunt cut.
    let taper_length = 5.0 + 10.0 * energy;
    let steps = (band_width * zoom / 0.75).ceil().max(8.0) as usize;
    let phase = meter.phase();
    // Builds the ribbon outline. `phase_offset` shifts the drift so a
    // second layer moves out of step; `scale` thickens the whole shape.
    let outline = |phase_offset: f32, scale: f32| {
        let mut top = Vec::with_capacity(steps + 1);
        let mut bottom = Vec::with_capacity(steps + 1);
        for step in 0..=steps {
            let u = step as f32 / steps as f32;
            let x = left + u * band_width;
            // Taper the entire cross-section to a point, but only over the last
            // `taper_length` points at each end, measured in points rather than
            // as a fraction so both ends are the same shape at any band width.
            let end_distance = u.min(1.0 - u) * band_width;
            let taper_progress = (end_distance / taper_length).clamp(0.0, 1.0);
            let taper = taper_progress * taper_progress * (3.0 - 2.0 * taper_progress);
            // Stationary organic profile: two slow waves of different pitch
            // drifting in opposite directions, normalised to 0.15..=1. The
            // deep range gives the ribbon real waists between two or three
            // lobes, so a loud frame still has a silhouette instead of
            // filling the pill edge to edge.
            let tau = std::f32::consts::TAU;
            let drift = phase + phase_offset;
            let profile = 0.575
                + 0.283 * (u * tau * 1.5 + drift).sin()
                + 0.142 * (u * tau * 3.1 - drift * 1.5).sin();
            // At silence the ribbon is a uniform 2.5 to 3.5 points thick and
            // breathes as a whole; during the opening morph it starts at the
            // idle dash's 5 points.
            let breath = ((elapsed * 1.6).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
            let silence_half = emath::lerp(1.25..=1.75, breath);
            let base_half = emath::lerp(2.5..=silence_half, t);
            let swell = energy * profile;
            let half = (base_half + swell * amplitude) * taper * scale;
            top.push(egui::pos2(x, center_y - half));
            bottom.push(egui::pos2(x, center_y + half));
        }
        (top, bottom)
    };

    // A single solid ribbon, no outline or glow: at the real 40-60 px size a
    // stroked edge and a bloom merge into a fuzzy blob, while a plain fill
    // keeps its silhouette. The colour lerps from the idle dash grey to blue-violet.
    let idle_color = egui::Color32::from_rgba_unmultiplied(196, 201, 210, 210);
    // The ribbon brightens toward a pale periwinkle as you speak, so loudness
    // shows as light as well as size.
    let lit = crate::palette::BRAND.lerp_to_gamma(
        crate::palette::BRAND_HIGHLIGHT,
        (energy * 1.2).clamp(0.0, 1.0) * 0.6,
    );
    let fill_color = idle_color.lerp_to_gamma(lit, t);
    // While the input clips, the tips of the ribbon warm to amber. The tint
    // is strongest at the ends and fades to nothing at the centre, so the
    // ribbon itself carries the warning instead of a second shape.
    let clip_color = egui::Color32::from_rgb(255, 176, 46);
    let clipping = meter.clipping();

    let feather = 1.0 / (painter.pixels_per_point() * zoom);
    let fill = |top: &[egui::Pos2], bottom: &[egui::Pos2], base_color: egui::Color32| {
        let colors: Vec<egui::Color32> = (0..top.len())
            .map(|index| {
                let color = if clipping {
                    let u = index as f32 / steps as f32;
                    let toward_tip = ((u - 0.5).abs() * 2.0).powi(2);
                    base_color.lerp_to_gamma(clip_color, toward_tip * t)
                } else {
                    base_color
                };
                color.gamma_multiply(opacity)
            })
            .collect();
        egui::Shape::mesh(feathered_ribbon(top, bottom, &colors, feather))
    };

    // A translucent echo behind the ribbon, thicker and drifting out of
    // step, only while there is voice. It gives the motion depth without a
    // glow, and it vanishes at silence so the idle lens stays crisp.
    let echo_alpha = (energy * 1.5).clamp(0.0, 1.0) * 0.3 * t;
    if echo_alpha > 0.01 {
        let (echo_top, echo_bottom) = outline(1.9, 1.45);
        painter.add(fill(
            &echo_top,
            &echo_bottom,
            fill_color.gamma_multiply(echo_alpha),
        ));
    }
    let (top, bottom) = outline(0.0, 1.0);
    painter.add(fill(&top, &bottom, fill_color));

    // A 1 px inner highlight just below the top edge gives the ribbon a hint
    // of depth without an outer bloom. Only once the pill is mostly open, so
    // the idle dash stays flat.
    let highlight_alpha = ((t - 0.6) * 2.5).clamp(0.0, 1.0) * 0.35;
    if highlight_alpha > 0.0 {
        let highlight: Vec<egui::Pos2> = top
            .iter()
            .map(|point| egui::pos2(point.x, point.y + 1.0 / zoom))
            .collect();
        painter.add(egui::Shape::line(
            highlight,
            egui::Stroke::new(
                1.0 / zoom,
                egui::Color32::WHITE.gamma_multiply(highlight_alpha * opacity),
            ),
        ));
    }
}

/// A filled ribbon between `top` and `bottom` (same length, left to right)
/// whose edges fade to transparent over `feather` points. egui anti-aliases
/// the shapes it tessellates, but not a raw mesh, which otherwise shows
/// stair-stepped edges.
pub(crate) fn feathered_ribbon(
    top: &[egui::Pos2],
    bottom: &[egui::Pos2],
    colors: &[egui::Color32],
    feather: f32,
) -> egui::Mesh {
    let mut mesh = egui::Mesh::default();
    let last = top.len().saturating_sub(1);
    for index in 0..top.len() {
        let (before, after) = (index.saturating_sub(1), (index + 1).min(last));
        // Each edge's outward normal; a flat edge gives straight up or down.
        let outward = |edge: &[egui::Pos2], sign: f32| {
            let along = edge[after] - edge[before];
            let normal = egui::vec2(along.y, -along.x).normalized() * sign;
            if normal.is_finite() {
                normal
            } else {
                egui::vec2(0.0, -sign)
            }
        };
        let (up, down) = (outward(top, 1.0), outward(bottom, -1.0));
        // Pull the solid core in by half the feather, but never past the
        // centre line, so thin tapered tips do not fold over.
        let half_thickness = (bottom[index].y - top[index].y).max(0.0) / 2.0;
        let inset = (feather / 2.0).min(half_thickness);
        let color = colors[index];
        mesh.colored_vertex(
            top[index] + up * (feather / 2.0),
            egui::Color32::TRANSPARENT,
        );
        mesh.colored_vertex(top[index] - up * inset, color);
        mesh.colored_vertex(bottom[index] - down * inset, color);
        mesh.colored_vertex(
            bottom[index] + down * (feather / 2.0),
            egui::Color32::TRANSPARENT,
        );
    }
    for index in 0..last as u32 {
        let (a, b) = (index * 4, index * 4 + 4);
        for edge in 0..3 {
            mesh.add_triangle(a + edge, a + edge + 1, b + edge);
            mesh.add_triangle(a + edge + 1, b + edge + 1, b + edge);
        }
    }
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::App;
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};

    #[test]
    fn dash_click_and_hold_with_ui_release() {
        const LISTENER_READY: &str = "MUMBL_TEST_DASH_LISTENER_READY";
        if let Ok(ready) = std::env::var(LISTENER_READY) {
            exercise_dash(ready.parse().unwrap());
            return;
        }

        // Isolate session detection and the fake recorder from other tests.
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let capture = dir.path().join("parec");
        fs::write(&capture, "#!/bin/sh\nexec /bin/sleep 5\n").unwrap();
        fs::set_permissions(&capture, fs::Permissions::from_mode(0o700)).unwrap();
        // On Wayland a working keyboard listener still leaves mouse release
        // to the UI. X11 falls back to the UI when its listener is unavailable
        // or missed the release.
        for (session, ready) in [
            ("wayland", false),
            ("wayland", true),
            ("x11", false),
            ("x11", true),
        ] {
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "overlay::tests::dash_click_and_hold_with_ui_release",
                ])
                .env_clear()
                .env("HOME", dir.path())
                .env("PATH", dir.path())
                .env("XDG_RUNTIME_DIR", dir.path())
                .env("XDG_SESSION_TYPE", session)
                .env(LISTENER_READY, ready.to_string())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{session} (listener ready = {ready})\n{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
        }
    }

    fn exercise_dash(listener_ready: bool) {
        let shared = Arc::new(Shared::new());
        // Recording refuses to start without an installed model.
        let model = mumbl_asr::model_path(&lock(&shared.config).model);
        // Only ever inside the child's temporary HOME, never a real model.
        assert!(model.starts_with(std::env::var("HOME").unwrap()));
        fs::create_dir_all(model.parent().unwrap()).unwrap();
        fs::write(&model, b"fake model").unwrap();
        shared
            .push_to_talk_ready
            .store(listener_ready, Ordering::SeqCst);
        let mut app = MumblApp::new(shared.clone(), None, None);
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        let mut frame = eframe::Frame::_new_kittest();
        let mut draw = |app: &mut MumblApp, events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    OVERLAY_WINDOW_SIZE.into(),
                )),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| app.ui(ui, &mut frame))
                .drop_without_applying_deltas();
        };
        let pos = egui::pos2(98.0, 67.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut app, vec![egui::Event::PointerMoved(pos)]);
        let before_click = lock(&shared.machine).id();
        draw(&mut app, vec![button(true), button(false)]);
        assert_eq!(
            lock(&shared.machine).id(),
            before_click,
            "quick click started a session"
        );
        for _ in 0..2 {
            draw(&mut app, vec![]);
        }
        assert_eq!(lock(&shared.machine).phase(), SessionPhase::Idle);
        assert!(app.mouse_recording.is_none());
        assert!(!shared.mouse_release_pending.load(Ordering::SeqCst));
        assert!(lock(&shared.recorder).is_none());

        if listener_ready && std::env::var("XDG_SESSION_TYPE").unwrap() == "x11" {
            let idle = || {
                let deadline = Instant::now() + Duration::from_secs(2);
                while lock(&shared.machine).phase() != SessionPhase::Idle {
                    assert!(Instant::now() < deadline, "take did not end");
                    thread::sleep(Duration::from_millis(10));
                }
                assert!(lock(&shared.error).is_none());
            };
            let worker = shared.hold_worker();
            // A quick release can reach the listener while the take is still
            // starting, before it waits for one. Otherwise the listener stops
            // the take first and the window's own release changes nothing.
            for listener_missed_it in [true, false] {
                draw(&mut app, vec![button(true)]);
                assert!(shared.mouse_release_pending.load(Ordering::SeqCst));
                assert!(lock(&shared.recorder).is_some());
                if !listener_missed_it {
                    shared.stop_recording().unwrap();
                }
                draw(&mut app, vec![button(false)]);
                assert!(lock(&shared.recorder).is_none(), "still recording");
                assert!(app.mouse_recording.is_none());
                assert!(!shared.mouse_release_pending.load(Ordering::SeqCst));
                idle();
            }
            // A release ends only the take its press started.
            draw(&mut app, vec![button(true)]);
            shared.cancel();
            shared.start_recording().unwrap();
            draw(&mut app, vec![button(false)]);
            assert_eq!(lock(&shared.machine).phase(), SessionPhase::Recording);
            shared.cancel();
            drop(worker);
            return;
        }

        // Hold the worker slot so starting skips the background prewarm,
        // which cannot load the placeholder model.
        let worker = shared.hold_worker();
        draw(&mut app, vec![button(true)]);
        assert!(app.mouse_recording.is_some());
        assert!(!shared.mouse_release_pending.load(Ordering::SeqCst));
        draw(&mut app, vec![]);
        assert_eq!(lock(&shared.machine).phase(), SessionPhase::Recording);
        assert!(lock(&shared.recorder).is_some());
        assert!(
            lock(&shared.error).is_none(),
            "held button retriggered recording"
        );
        drop(worker);
        draw(&mut app, vec![button(false)]);
        assert!(app.mouse_recording.is_none());
        assert!(lock(&shared.recorder).is_none());
        // The silent fake recording is discarded asynchronously after stop.
        let deadline = Instant::now() + Duration::from_secs(2);
        while lock(&shared.machine).phase() == SessionPhase::Finalizing {
            assert!(Instant::now() < deadline, "recorder did not stop");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(lock(&shared.machine).phase(), SessionPhase::Idle);
    }

    #[test]
    fn processing_dots_rise_in_turn_then_rest() {
        let samples =
            |index| (0..1200).map(move |ms| processing_dot_lift(ms as f32 / 1000.0, index));
        for index in 0..3 {
            assert!(samples(index).all(|lift| (0.0..=1.0).contains(&lift)));
            assert!(samples(index).any(|lift| lift > 0.99));
        }
        // Staggered: when the first dot peaks, the last has not started.
        assert!(processing_dot_lift(0.25, 0) > 0.99);
        assert_eq!(processing_dot_lift(0.25, 2), 0.0);
        // A shared pause closes every cycle.
        assert!((0..3).all(|index| processing_dot_lift(1.15, index) == 0.0));
    }

    #[test]
    fn ribbon_edges_fade_out_around_a_solid_core() {
        let top = [
            egui::pos2(0.0, 10.0),
            egui::pos2(5.0, 6.0),
            egui::pos2(10.0, 10.0),
        ];
        let bottom = [
            egui::pos2(0.0, 10.0),
            egui::pos2(5.0, 14.0),
            egui::pos2(10.0, 10.0),
        ];
        let solid = egui::Color32::WHITE;
        let mesh = feathered_ribbon(&top, &bottom, &[solid; 3], 1.0);
        assert_eq!(mesh.vertices.len(), 12);
        assert_eq!(mesh.indices.len(), 2 * 6 * 3);
        assert!(
            mesh.indices
                .iter()
                .all(|&index| (index as usize) < mesh.vertices.len())
        );
        let middle = &mesh.vertices[4..8];
        // Outer rows are transparent and outside the edges; the core is solid and inside.
        assert_eq!(middle[0].color, egui::Color32::TRANSPARENT);
        assert_eq!(middle[3].color, egui::Color32::TRANSPARENT);
        assert!(middle[0].pos.y < 6.0 && middle[1].pos.y > 6.0);
        assert!(middle[3].pos.y > 14.0 && middle[2].pos.y < 14.0);
        assert_eq!(middle[1].color, solid);
        // A zero-thickness tip keeps its core on the centre line.
        assert_eq!(mesh.vertices[1].pos, mesh.vertices[2].pos);
    }

    #[test]
    fn alert_shake_settles() {
        assert_eq!(alert_shake(0.0), 0.0);
        assert!((0..50).any(|ms| alert_shake(0.08 + ms as f32 / 100.0).abs() > 1.5));
        assert!(alert_shake(0.5).abs() < 1e-3);
        assert_eq!(alert_shake(2.0), 0.0);
    }

    #[test]
    fn live_text_keeps_its_newest_two_lines_inside_the_window() {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        let window = egui::Rect::from_min_size(egui::Pos2::ZERO, OVERLAY_WINDOW_SIZE.into());
        let visual = egui::Rect::from_center_size(
            egui::pos2(window.center().x, window.bottom() - 27.0),
            OverlayMode::Recording.size(),
        );
        let text = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen";
        let mut shown = Vec::new();
        for _ in 0..2 {
            let mut output = ctx.run_ui(Default::default(), |ui| {
                paint_live_text(ui.painter(), visual, window.width(), text, 1.0);
            });
            output.textures_delta.clear();
            shown = output
                .shapes
                .into_iter()
                .filter_map(|clipped| match clipped.shape {
                    egui::Shape::Text(t) => Some((t.galley.clone(), t.pos)),
                    _ => None,
                })
                .collect();
        }
        let (galley, pos) = &shown[0];
        assert_eq!(galley.rows.len(), 2);
        assert!(galley.text().ends_with("fourteen fifteen"));
        assert!(!galley.text().starts_with("one "));
        assert!(
            pos.y >= window.top() && galley.rect.translate(pos.to_vec2()).bottom() < visual.top()
        );
    }
}
