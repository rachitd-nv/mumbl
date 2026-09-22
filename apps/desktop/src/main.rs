use anyhow::{Context, Result, bail};
use eframe::{egui, emath};
use mumbl_asr::{WorkerClient, WorkerRequest};
use mumbl_audio::{Chunk, Recorder, RecordingTooShort, SegmenterConfig};
use mumbl_core::{
    ControlCommand, ControlResponse, SessionMachine, SessionPhase, SpokenPiece, UserConfig,
};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    },
    thread,
    time::{Duration, Instant},
};

fn main() -> Result<()> {
    let shared = Arc::new(Shared::new());
    start_control_server(shared.clone())?;
    let monitor = mumbl_platform::active_monitor();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(OVERLAY_WINDOW_SIZE)
            .with_min_inner_size(OVERLAY_WINDOW_SIZE)
            .with_max_inner_size(OVERLAY_WINDOW_SIZE)
            .with_resizable(false)
            .with_decorations(false)
            .with_transparent(true)
            .with_has_shadow(true)
            .with_taskbar(false)
            .with_active(false)
            .with_window_type(egui::X11WindowType::Dock)
            .with_always_on_top(),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Mumbl",
        options,
        Box::new(move |cc| {
            shared.set_context(cc.egui_ctx.clone());
            start_push_to_talk(shared.clone());
            shared.prewarm_worker();
            if let Some(monitor) = monitor {
                thread::spawn(move || mumbl_platform::position_overlay(monitor));
            }
            Ok(Box::new(MumblApp {
                input_shape: InputShape::new(cc),
                monitor,
                resize_requested_at: None,
                shared,
                replacement_from: String::new(),
                replacement_to: String::new(),
                settings_open: false,
                mouse_recording: false,
                overlay_mode: OverlayMode::Idle,
                error_shown_at: None,
                wave: WaveAnimation::new(),
                meter: LevelMeter::new(),
            }))
        }),
    );
    let _ = fs::remove_file(mumbl_platform::socket_path());
    result.map_err(|error| anyhow::anyhow!(error.to_string()))
}

/// Background transcription of the chunks committed during one recording.
type ChunkPump = thread::JoinHandle<Result<Vec<SpokenPiece>>>;

struct Shared {
    machine: Mutex<SessionMachine>,
    recorder: Mutex<Option<Recorder>>,
    pump: Mutex<Option<ChunkPump>>,
    worker: Mutex<Option<WorkerClient>>,
    config: Mutex<UserConfig>,
    status: Mutex<String>,
    error: Mutex<Option<String>>,
    context: Mutex<Option<egui::Context>>,
    focus_target: Mutex<Option<mumbl_platform::FocusTarget>>,
    model_installing: AtomicBool,
    push_to_talk_ready: AtomicBool,
    /// A recording was started by holding the dash; the X11 input thread stops
    /// it when the left button is released anywhere on screen.
    mouse_release_pending: AtomicBool,
    show_settings_requested: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        let config = load_config().unwrap_or_default();
        let initial_status = if mumbl_asr::model_path(&config.model).is_file() {
            "Ready for offline dictation."
        } else {
            "Ready. Install a model before first dictation."
        };
        Self {
            machine: Mutex::new(SessionMachine::default()),
            recorder: Mutex::new(None),
            pump: Mutex::new(None),
            worker: Mutex::new(None),
            config: Mutex::new(config),
            status: Mutex::new(initial_status.into()),
            error: Mutex::new(None),
            context: Mutex::new(None),
            focus_target: Mutex::new(None),
            model_installing: AtomicBool::new(false),
            push_to_talk_ready: AtomicBool::new(false),
            mouse_release_pending: AtomicBool::new(false),
            show_settings_requested: AtomicBool::new(false),
        }
    }
    fn set_context(&self, ctx: egui::Context) {
        *self.context.lock().unwrap() = Some(ctx);
    }
    fn repaint(&self) {
        if let Some(ctx) = self.context.lock().unwrap().as_ref() {
            ctx.request_repaint();
        }
    }
    fn set_status(&self, value: impl Into<String>) {
        *self.status.lock().unwrap() = value.into();
        self.repaint();
    }
    fn set_error(&self, value: impl Into<String>) {
        *self.error.lock().unwrap() = Some(value.into());
        self.repaint();
    }

    fn start_recording(self: &Arc<Self>) -> Result<()> {
        *self.focus_target.lock().unwrap() = mumbl_platform::focused_window();
        let id = self.machine.lock().unwrap().start()?;
        let config = self.config.lock().unwrap().clone();
        match Recorder::start_with(
            config.microphone.as_deref(),
            SegmenterConfig::streaming(config.streaming),
        ) {
            Ok(mut recorder) => {
                let chunks = recorder
                    .take_chunks()
                    .context("recorder did not provide a chunk stream")?;
                let audio_path = recorder.path().context("recording buffer is missing")?;
                let shared = self.clone();
                let pump = thread::Builder::new()
                    .name("mumbl-chunk-pump".into())
                    .spawn(move || shared.pump_chunks(id, chunks, audio_path, &config))
                    .context("start chunk transcription")?;
                *self.pump.lock().unwrap() = Some(pump);
                *self.recorder.lock().unwrap() = Some(recorder);
                self.set_status(format!("Recording (session {id})…"));
                Ok(())
            }
            Err(error) => {
                *self.focus_target.lock().unwrap() = None;
                let _ = self.machine.lock().unwrap().fail(id);
                Err(error)
            }
        }
    }

    /// Transcribes chunks as the segmenter commits them, in order, while the
    /// recording is still running. Returns once the channel closes, i.e. after
    /// the tail chunk that follows stop or cancel.
    fn pump_chunks(
        self: &Arc<Self>,
        id: u64,
        chunks: Receiver<Chunk>,
        audio_path: PathBuf,
        config: &UserConfig,
    ) -> Result<Vec<SpokenPiece>> {
        let model = mumbl_asr::model_path(&config.model);
        if !model.is_file() {
            bail!("model '{}' is not installed", config.model)
        }
        let language = if config.model.ends_with(".en") {
            Some("en".to_owned())
        } else {
            None
        };
        let mut pieces: Vec<SpokenPiece> = Vec::new();
        for chunk in chunks {
            if self.machine.lock().unwrap().id() != id {
                bail!("session was cancelled")
            }
            let committed = mumbl_core::join_pieces(&pieces);
            let request = WorkerRequest {
                id,
                audio_path: audio_path.clone(),
                language: language.clone(),
                chunk: Some(chunk.index),
                byte_offset: Some(chunk.byte_offset),
                byte_length: Some(chunk.byte_length),
                initial_prompt: (!committed.is_empty()).then_some(committed),
            };
            let text = self.transcribe_with_worker(&model, &request)?;
            pieces.push(SpokenPiece {
                start_ms: chunk.speech_start_ms,
                end_ms: chunk.speech_end_ms,
                text,
            });
        }
        Ok(pieces)
    }

    /// Sends one request to the resident worker, restarting it once on failure.
    fn transcribe_with_worker(&self, model: &Path, request: &WorkerRequest) -> Result<String> {
        let mut worker_guard = self.worker.lock().unwrap();
        if worker_guard.is_none() {
            *worker_guard = Some(WorkerClient::spawn_preferred(model)?);
        }
        match worker_guard.as_mut().unwrap().transcribe(request) {
            Ok(text) => Ok(text),
            Err(first) => {
                *worker_guard = None;
                let mut replacement = WorkerClient::spawn_preferred(model)?;
                let retry = replacement
                    .transcribe(request)
                    .with_context(|| format!("inference retry after: {first:#}"))?;
                *worker_guard = Some(replacement);
                Ok(retry)
            }
        }
    }

    fn stop_recording(self: &Arc<Self>) -> Result<()> {
        let recorder = self
            .recorder
            .lock()
            .unwrap()
            .take()
            .context("there is no active recording")?;
        self.mouse_release_pending.store(false, Ordering::SeqCst);
        let pump = self.pump.lock().unwrap().take();
        let id = self.machine.lock().unwrap().id();
        self.machine
            .lock()
            .unwrap()
            .transition(id, SessionPhase::Finalizing)?;
        self.set_status("Finalizing audio…");
        let shared = self.clone();
        thread::spawn(move || {
            let result = (|| -> Result<()> {
                let recording = recorder.stop()?;
                if recording.duration > Duration::from_secs(mumbl_core::MAX_RECORDING_SECONDS) {
                    bail!("recording exceeded the 120 second limit")
                }
                shared
                    .machine
                    .lock()
                    .unwrap()
                    .transition(id, SessionPhase::Transcribing)?;
                shared.set_status("Transcribing locally…");
                let config = shared.config.lock().unwrap().clone();
                // The pump has been transcribing committed phrases during the
                // recording; only the tail chunk is usually still outstanding.
                let pieces = pump
                    .context("chunk transcription was not running")?
                    .join()
                    .map_err(|_| anyhow::anyhow!("chunk transcription thread panicked"))??;
                // Keep the capture file alive until every chunk has been read.
                drop(recording);
                let raw = mumbl_core::join_pieces(&pieces);
                if raw.trim().is_empty() {
                    return Err(NoSpeechDetected.into());
                }
                let transcript =
                    shared
                        .machine
                        .lock()
                        .unwrap()
                        .finish(id, raw, &config.replacements)?;
                shared.set_status("Transcript ready");
                if config.automatic_delivery {
                    let target = shared.focus_target.lock().unwrap().take();
                    match mumbl_platform::deliver_text_to(&transcript.cleaned, target.as_ref())? {
                        mumbl_platform::DeliveryOutcome::Attempted => {
                            let mut machine = shared.machine.lock().unwrap();
                            machine.transition(id, SessionPhase::DeliveryAttempted)?;
                            machine.transition(id, SessionPhase::Idle)?;
                            shared.set_status(
                                "Paste attempted; the transcript is retained for recovery.",
                            );
                        }
                        mumbl_platform::DeliveryOutcome::ManualRequired => shared.set_status(
                            "Automatic delivery unavailable. Copy the transcript manually.",
                        ),
                    }
                } else {
                    *shared.focus_target.lock().unwrap() = None;
                    mumbl_platform::copy_text(&transcript.cleaned)?;
                    shared.set_status("Transcript copied. Paste it where you need it.");
                }
                Ok(())
            })();
            if let Err(error) = result {
                let current = shared.machine.lock().unwrap().id();
                if current != id {
                    return;
                }
                if is_soft_failure(&error) {
                    // A brief tap or silence is not a failure worth an error banner:
                    // drop straight back to idle.
                    *shared.focus_target.lock().unwrap() = None;
                    let _ = shared.machine.lock().unwrap().discard(id);
                    shared.set_status("Nothing to transcribe; no text was inserted.");
                } else {
                    let _ = shared.machine.lock().unwrap().fail(id);
                    shared.set_error(format!("{error:#}"));
                    shared.set_status("Dictation failed; no text was inserted.");
                }
            }
        });
        Ok(())
    }

    fn cancel(&self) {
        self.mouse_release_pending.store(false, Ordering::SeqCst);
        if let Some(recorder) = self.recorder.lock().unwrap().take() {
            recorder.cancel();
        }
        // The segmenter closes its channel on cancel, so the pump winds down on
        // its own; its result is discarded.
        drop(self.pump.lock().unwrap().take());
        self.machine.lock().unwrap().cancel();
        *self.focus_target.lock().unwrap() = None;
        self.set_status("Cancelled. Late results will be ignored.");
    }

    fn copy_last(&self) -> Result<()> {
        let text = self
            .machine
            .lock()
            .unwrap()
            .last()
            .map(|t| t.cleaned.clone())
            .context("there is no transcript to copy")?;
        mumbl_platform::copy_text(&text)?;
        self.set_status("Last transcript copied.");
        Ok(())
    }

    fn toggle(self: &Arc<Self>) -> Result<()> {
        let phase = self.machine.lock().unwrap().phase();
        if phase == SessionPhase::Recording {
            self.stop_recording()
        } else {
            self.start_recording()
        }
    }

    fn prewarm_worker(self: &Arc<Self>) {
        let shared = self.clone();
        thread::spawn(move || {
            let config = shared.config.lock().unwrap().clone();
            let model = mumbl_asr::model_path(&config.model);
            if !model.is_file() {
                return;
            }
            let Ok(worker) = WorkerClient::spawn_preferred(&model) else {
                return;
            };
            let backend = worker.backend().to_owned();
            let mut current = shared.worker.lock().unwrap();
            if current.is_none() {
                *current = Some(worker);
                drop(current);
                shared.set_status(format!(
                    "Ready for offline dictation ({backend} inference)."
                ));
            }
        });
    }

    fn activate_model(self: &Arc<Self>, model: &str) -> Result<()> {
        if !mumbl_asr::model_path(model).is_file() {
            bail!("model '{model}' is not installed")
        }
        {
            let mut config = self.config.lock().unwrap();
            config.model = model.to_owned();
            save_config(&config)?;
        }
        *self.worker.lock().unwrap() = None;
        self.set_status(format!("Using {model}. Loading it for offline dictation…"));
        self.prewarm_worker();
        Ok(())
    }
}

/// Whisper returned an empty transcript; treated like a too-short recording.
#[derive(Debug)]
struct NoSpeechDetected;

impl std::fmt::Display for NoSpeechDetected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no speech was detected")
    }
}

impl std::error::Error for NoSpeechDetected {}

/// Outcomes that should return the overlay to idle instead of showing an error.
fn is_soft_failure(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.is::<RecordingTooShort>() || cause.is::<NoSpeechDetected>())
}

/// How long a real failure stays on screen before the overlay returns to idle.
const ERROR_DISPLAY_SECS: f32 = 3.0;

struct MumblApp {
    shared: Arc<Shared>,
    replacement_from: String,
    replacement_to: String,
    settings_open: bool,
    mouse_recording: bool,
    overlay_mode: OverlayMode,
    error_shown_at: Option<Instant>,
    wave: WaveAnimation,
    meter: LevelMeter,
    input_shape: Option<InputShape>,
    monitor: Option<mumbl_platform::MonitorRect>,
    /// When the window was last asked to return to `OVERLAY_WINDOW_SIZE`.
    resize_requested_at: Option<Instant>,
}

/// Duration of the idle ⇄ recording morph.
const WAVE_TRANSITION_SECS: f32 = 0.22;

/// Drives the idle ⇄ recording morph from a wall clock owned by the app.
///
/// egui's `animate_bool` advances by the real frame delta when the previous
/// frame requested a repaint. After the overlay has sat idle for a while, the
/// first frame after a hotkey press sees a delta of hundreds of milliseconds
/// and the whole morph completes in one step. Mouse clicks never hit this
/// because hovering keeps frames flowing. This clock resets on the toggle
/// frame and caps each step, so the morph plays the same either way.
struct WaveAnimation {
    target: bool,
    /// Linear progress 0..=1 before easing.
    value: f32,
    last_tick: Instant,
}

impl WaveAnimation {
    /// Longest single step; frames slower than this animate in slow motion
    /// instead of skipping ahead.
    const MAX_STEP_SECS: f32 = 1.0 / 20.0;

    fn new() -> Self {
        Self {
            target: false,
            value: 0.0,
            last_tick: Instant::now(),
        }
    }

    /// Advances towards `target` and returns the eased progress.
    fn tick(&mut self, target: bool) -> f32 {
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

    fn in_progress(&self) -> bool {
        0.0 < self.value && self.value < 1.0
    }
}

/// Envelope follower behind the recording meter.
///
/// The ribbon's shape is a fixed, slowly drifting profile; this only decides
/// how thick it is. Loudness rises instantly and decays gradually so the
/// ribbon swells and settles instead of jittering, and the record dot is
/// tinted while clipping.
struct LevelMeter {
    /// Envelope-followed loudness in 0..=1.
    smoothed: f32,
    last_tick: Instant,
    /// Until when the record dot shows the clipping tint.
    clipping_until: Option<Instant>,
    active: bool,
}

impl LevelMeter {
    /// Time for the displayed level to fall by about two thirds.
    const RELEASE_SECS: f32 = 0.18;
    /// Peak at or above this is treated as clipping.
    const CLIP_PEAK: f32 = 0.95;
    const CLIP_HOLD: Duration = Duration::from_millis(400);

    fn new() -> Self {
        Self {
            smoothed: 0.0,
            last_tick: Instant::now(),
            clipping_until: None,
            active: false,
        }
    }

    /// Marks the end of a recording so the next one starts from silence.
    fn finish(&mut self) {
        self.active = false;
    }

    /// Feeds the latest loudness and peak and returns the smoothed loudness.
    fn feed(&mut self, loudness: f32, peak: f32) -> f32 {
        if !self.active {
            *self = Self::new();
            self.active = true;
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        if peak >= Self::CLIP_PEAK {
            self.clipping_until = Some(now + Self::CLIP_HOLD);
        }
        // Instant attack, exponential release tied to wall time.
        self.smoothed = if loudness >= self.smoothed {
            loudness
        } else {
            let keep = (-dt / Self::RELEASE_SECS).exp();
            (self.smoothed * keep).max(loudness)
        };
        self.smoothed
    }

    fn clipping(&self) -> bool {
        self.clipping_until
            .is_some_and(|until| Instant::now() < until)
    }
}

/// The window is always this large (the recording pill's footprint). Every state
/// is drawn inside it, so state changes never resize or move the X11 window,
/// which is what caused the flicker and clipping at the start of the morph.
const OVERLAY_WINDOW_SIZE: [f32; 2] = [196.0, 54.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverlayMode {
    Idle,
    Recording,
    Processing,
    Error,
}

impl OverlayMode {
    fn from_phase(phase: SessionPhase) -> Self {
        match phase {
            SessionPhase::Recording => Self::Recording,
            SessionPhase::Finalizing | SessionPhase::Transcribing | SessionPhase::Transforming => {
                Self::Processing
            }
            SessionPhase::Error => Self::Error,
            _ => Self::Idle,
        }
    }

    fn size(self) -> egui::Vec2 {
        match self {
            Self::Idle => egui::vec2(72.0, 22.0),
            Self::Recording => egui::vec2(136.0, 46.0),
            Self::Processing => egui::vec2(112.0, 42.0),
            Self::Error => egui::vec2(148.0, 44.0),
        }
    }
}

impl eframe::App for MumblApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self
            .shared
            .show_settings_requested
            .swap(false, Ordering::SeqCst)
        {
            self.settings_open = true;
        }
        if self.mouse_recording
            && ctx.input(|input| input.pointer.button_released(egui::PointerButton::Primary))
        {
            self.mouse_recording = false;
            if self.shared.machine.lock().unwrap().phase() == SessionPhase::Recording
                && let Err(error) = self.shared.stop_recording()
            {
                self.shared.set_error(format!("{error:#}"));
            }
        }
        if self.shared.machine.lock().unwrap().phase() == SessionPhase::Recording {
            if self
                .shared
                .recorder
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|r| {
                    r.elapsed() >= Duration::from_secs(mumbl_core::MAX_RECORDING_SECONDS)
                })
                && let Err(error) = self.shared.stop_recording()
            {
                self.shared.set_error(format!("{error:#}"));
            }
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        let mut phase = self.shared.machine.lock().unwrap().phase();
        if phase == SessionPhase::Error {
            // Errors are transient: show the banner briefly, then go back to idle so
            // the overlay never gets stuck on "Dictation failed".
            let shown_at = *self.error_shown_at.get_or_insert_with(Instant::now);
            let remaining =
                Duration::from_secs_f32(ERROR_DISPLAY_SECS).saturating_sub(shown_at.elapsed());
            if remaining.is_zero() {
                let mut machine = self.shared.machine.lock().unwrap();
                machine.dismiss_error();
                phase = machine.phase();
                self.error_shown_at = None;
            } else {
                ctx.request_repaint_after(remaining);
            }
        } else {
            self.error_shown_at = None;
        }
        let target_mode = OverlayMode::from_phase(phase);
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
        let mode = if target_mode == OverlayMode::Idle
            && self.overlay_mode == OverlayMode::Recording
            && wave_progress > 0.01
        {
            OverlayMode::Recording
        } else {
            target_mode
        };
        if mode != self.overlay_mode {
            self.set_overlay_mode(&ctx, mode);
        }
        self.enforce_window_size(ui);
        self.overlay_ui(ui, wave_progress);
        if !self.settings_open {
            return;
        }
        let mut close_settings = false;
        let settings_viewport = egui::ViewportId::from_hash_of("mumbl-settings");
        ctx.show_viewport_immediate(
            settings_viewport,
            egui::ViewportBuilder::default()
                .with_title("Mumbl Settings")
                .with_inner_size([680.0, 640.0])
                .with_min_inner_size([520.0, 460.0])
                .with_decorations(true)
                .with_resizable(true)
                .with_transparent(false)
                .with_close_button(false)
                .with_taskbar(true),
            |ui, _class| {
                if ui.input(|input| input.viewport().close_requested()) {
                    ctx.send_viewport_cmd_to(
                        settings_viewport,
                        egui::ViewportCommand::CancelClose,
                    );
                    close_settings = true;
                    return;
                }
                ui.painter()
                    .rect_filled(ui.max_rect(), 0.0, ui.visuals().panel_fill);
                egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Mumbl settings");
                if ui.button("Close settings").clicked() {
                    close_settings = true;
                }
                if ui.button("Quit").clicked() {
                    ctx.send_viewport_cmd_to(
                        egui::ViewportId::ROOT,
                        egui::ViewportCommand::Close,
                    );
                }
            });
            ui.label("Offline voice dictation for GNOME and KDE");
            ui.collapsing("How to use", |ui| {
                ui.label("1. Select a microphone and make sure the local model is installed.");
                ui.label("2. Focus a text field, then hold the Windows-logo key + Ctrl while speaking.");
                ui.label("3. Release either key to transcribe and paste into the original field.");
                ui.label("4. Use Copy last if the target application blocks automatic paste.");
                ui.label("5. Automatic paste never presses Enter or submits the text.");
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.strong(format!("State: {phase:?}"));
                ui.label(self.shared.status.lock().unwrap().clone());
            });
            if let Some(error) = self.shared.error.lock().unwrap().clone() {
                ui.colored_label(egui::Color32::from_rgb(190, 55, 55), error);
                if ui.button("Dismiss error").clicked() {
                    *self.shared.error.lock().unwrap() = None;
                }
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let label = if phase == SessionPhase::Recording {
                    "Stop and transcribe"
                } else {
                    "Start recording"
                };
                if ui
                    .add_enabled(
                        !matches!(
                            phase,
                            SessionPhase::Finalizing
                                | SessionPhase::Transcribing
                                | SessionPhase::Transforming
                        ),
                        egui::Button::new(label),
                    )
                    .clicked()
                    && let Err(error) = self.shared.toggle()
                {
                    self.shared.set_error(format!("{error:#}"));
                }
                if ui.button("Cancel").clicked() {
                    self.shared.cancel();
                }
                if ui.button("Copy last").clicked()
                    && let Err(error) = self.shared.copy_last()
                {
                    self.shared.set_error(format!("{error:#}"));
                }
            });
            if phase == SessionPhase::Recording {
                let recorder = self.shared.recorder.lock().unwrap();
                let level = recorder.as_ref().map(Recorder::level).unwrap_or(0.0);
                let elapsed = recorder
                    .as_ref()
                    .map(|recording| recording.elapsed().as_secs_f32())
                    .unwrap_or(0.0);
                ui.add(
                    egui::ProgressBar::new(level)
                        .text(format!("Microphone level · {elapsed:.1}s")),
                );
            }
            ui.separator();
            ui.heading("Microphone");
            let sources: Vec<_> = mumbl_platform::list_audio_sources()
                .into_iter()
                .filter(|source| !source.monitor)
                .collect();
            let current_microphone = self.shared.config.lock().unwrap().microphone.clone();
            let mut next_microphone = current_microphone.clone();
            let default_source = mumbl_platform::default_audio_source_name();
            let default_label = default_source
                .as_deref()
                .and_then(|name| sources.iter().find(|source| source.name == name))
                .map(|source| format!("System default — {}", source.description))
                .unwrap_or_else(|| "System default".to_owned());
            let selected_microphone = current_microphone
                .as_deref()
                .and_then(|name| sources.iter().find(|source| source.name == name))
                .map(|source| source.description.clone())
                .unwrap_or_else(|| default_label.clone());
            egui::ComboBox::from_id_salt("microphone")
                .selected_text(selected_microphone)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut next_microphone, None, &default_label);
                    for source in &sources {
                        ui.selectable_value(
                            &mut next_microphone,
                            Some(source.name.clone()),
                            &source.description,
                        );
                    }
                });
            if next_microphone != current_microphone {
                let mut config = self.shared.config.lock().unwrap();
                config.microphone = next_microphone;
                if let Err(error) = save_config(&config) {
                    self.shared.set_error(format!("save settings: {error:#}"));
                }
            }
            ui.separator();
            ui.heading("Local model");
            let model = self.shared.config.lock().unwrap().model.clone();
            let model_installing = self.shared.model_installing.load(Ordering::SeqCst);
            ui.label("Larger models recognize names, punctuation, and longer phrases more reliably. Both Best profiles use Whisper large-v3-turbo, which is faster and more accurate than Precise.");
            for profile in mumbl_asr::MODEL_PROFILES {
                let installed = mumbl_asr::model_path(profile.name).is_file();
                let requested = ui.horizontal(|ui| {
                    let radio_clicked = ui
                        .radio(model == profile.name, profile.label)
                        .clicked();
                    ui.label(format!(
                        "{} · {} · {}",
                        profile.name, profile.approximate_size, profile.description
                    ));
                    let button_text = if model == profile.name {
                        "Active"
                    } else if installed {
                        "Use"
                    } else if model_installing {
                        "Waiting…"
                    } else {
                        "Download & use"
                    };
                    let button_clicked = ui
                        .add_enabled(
                            model != profile.name && !model_installing,
                            egui::Button::new(button_text),
                        )
                        .clicked();
                    (radio_clicked || button_clicked)
                        && model != profile.name
                        && !model_installing
                }).inner;
                if requested {
                    let shared = self.shared.clone();
                    let selected = profile.name.to_owned();
                    if installed {
                        if let Err(error) = shared.activate_model(&selected) {
                            shared.set_error(format!("select model: {error:#}"));
                        }
                    } else if !shared.model_installing.swap(true, Ordering::SeqCst) {
                        shared.set_status(format!(
                            "Downloading and verifying {selected} ({})…",
                            profile.approximate_size
                        ));
                        thread::spawn(move || {
                            match mumbl_asr::install_model(&selected)
                                .and_then(|_| shared.activate_model(&selected))
                            {
                                Ok(()) => {
                                    shared.set_status(format!("{selected} is installed and active."))
                                }
                                Err(error) => {
                                    shared.set_error(format!("{error:#}"));
                                    shared.set_status("Model download failed.");
                                }
                            }
                            shared.model_installing.store(false, Ordering::SeqCst);
                            shared.repaint();
                        });
                    }
                }
            }
            if model_installing {
                ui.spinner();
                ui.label("Downloading and verifying the selected model…");
            }
            ui.separator();
            ui.heading("Delivery and privacy");
            let mut config = self.shared.config.lock().unwrap().clone();
            if ui
                .checkbox(
                    &mut config.automatic_delivery,
                    "Automatically paste after transcription",
                )
                .changed()
            {
                *self.shared.config.lock().unwrap() = config.clone();
                if let Err(error) = save_config(&config) {
                    self.shared.set_error(format!("save settings: {error:#}"));
                }
            }
            ui.label("Automatic mode attempts a clipboard paste into the currently focused app. Mumbl never presses Enter. Manual mode copies the result and keeps it available here.");
            ui.separator();
            ui.heading("Speed");
            let mut config = self.shared.config.lock().unwrap().clone();
            if ui
                .checkbox(
                    &mut config.streaming,
                    "Transcribe while recording",
                )
                .changed()
            {
                *self.shared.config.lock().unwrap() = config.clone();
                if let Err(error) = save_config(&config) {
                    self.shared.set_error(format!("save settings: {error:#}"));
                }
            }
            ui.label("Finished phrases are recognised during pauses while you are still speaking, so only the last phrase remains after you release. Turn off to transcribe the whole recording at once.");
            let vad = mumbl_asr::installed_vad_model().is_some();
            ui.label(if vad {
                "Voice activity detection: Silero model installed; silence is trimmed before recognition."
            } else {
                "Voice activity detection: not installed. Run `mumblctl install-model silero-vad` to trim silence and reduce false phrases."
            });
            ui.separator();
            ui.heading("Phrase replacements");
            ui.label("Literal replacements run in order. The raw transcript remains available.");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.replacement_from)
                        .hint_text("heard phrase")
                        .desired_width(180.0),
                );
                ui.label("to");
                ui.add(
                    egui::TextEdit::singleline(&mut self.replacement_to)
                        .hint_text("replacement")
                        .desired_width(180.0),
                );
                if ui
                    .add_enabled(
                        !self.replacement_from.trim().is_empty(),
                        egui::Button::new("Add"),
                    )
                    .clicked()
                {
                    let mut config = self.shared.config.lock().unwrap();
                    config.replacements.push(mumbl_core::Replacement {
                        from: self.replacement_from.clone(),
                        to: self.replacement_to.clone(),
                    });
                    if let Err(error) = save_config(&config) {
                        self.shared.set_error(format!("save settings: {error:#}"));
                    }
                    self.replacement_from.clear();
                    self.replacement_to.clear();
                }
            });
            let replacements = self.shared.config.lock().unwrap().replacements.clone();
            let mut remove_index = None;
            for (index, replacement) in replacements.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(format!("{} → {}", replacement.from, replacement.to));
                    if ui.small_button("Remove").clicked() {
                        remove_index = Some(index);
                    }
                });
            }
            if let Some(index) = remove_index {
                let mut config = self.shared.config.lock().unwrap();
                config.replacements.remove(index);
                if let Err(error) = save_config(&config) {
                    self.shared.set_error(format!("save settings: {error:#}"));
                }
            }
            ui.separator();
            ui.heading("Last transcript");
            let transcript = self.shared.machine.lock().unwrap().last().cloned();
            if let Some(transcript) = transcript {
                let mut cleaned = transcript.cleaned;
                ui.add(
                    egui::TextEdit::multiline(&mut cleaned)
                        .desired_rows(6)
                        .interactive(false),
                );
                ui.collapsing("Raw transcript", |ui| {
                    ui.label(transcript.raw);
                });
            } else {
                ui.label("No completed transcript in this session.");
            }
            ui.separator();
            let report = mumbl_platform::doctor();
            ui.collapsing("Diagnostics", |ui| {
                ui.label(format!(
                    "Desktop: {} · Session: {}",
                    report.desktop, report.session_type
                ));
                ui.label(format!(
                    "Automatic delivery adapter: {}",
                    report.automatic_delivery.as_deref().unwrap_or("none")
                ));
                ui.label(format!(
                    "Detected microphones: {}",
                    report.audio_sources.iter().filter(|s| !s.monitor).count()
                ));
            });
                });
            },
        );
        if close_settings {
            self.settings_open = false;
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shared.cancel();
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }
}

impl MumblApp {
    fn overlay_ui(&mut self, ui: &mut egui::Ui, wave_progress: f32) {
        let rect = ui.max_rect();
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
            && ui.input(|input| input.pointer.button_pressed(egui::PointerButton::Primary))
            && !matches!(self.overlay_mode, OverlayMode::Processing)
        {
            match self.shared.start_recording() {
                Ok(()) => {
                    // The X11 input thread sees the button release even when the
                    // pointer has left the dash; otherwise rely on egui's events.
                    if self.shared.push_to_talk_ready.load(Ordering::SeqCst) {
                        self.shared
                            .mouse_release_pending
                            .store(true, Ordering::SeqCst);
                    } else {
                        self.mouse_recording = true;
                    }
                }
                Err(error) => self.shared.set_error(format!("{error:#}")),
            }
        }
        let painter = ui.painter();
        match self.overlay_mode {
            OverlayMode::Idle => {
                let ready = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
                let color = if ready {
                    egui::Color32::from_rgba_unmultiplied(196, 201, 210, 210)
                } else {
                    egui::Color32::from_rgb(235, 91, 91)
                };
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
                let pill_size = egui::vec2(
                    emath::lerp(44.0..=full.width(), t),
                    emath::lerp(9.0..=full.height(), t),
                );
                let pill = egui::Rect::from_center_size(rect.center(), pill_size);
                painter.rect_filled(
                    pill,
                    egui::CornerRadius::same((pill_size.y / 2.0).min(24.0) as u8),
                    egui::Color32::from_rgba_unmultiplied(23, 24, 29, 248).gamma_multiply(t),
                );
                let recorder = self.shared.recorder.lock().unwrap();
                let level = recorder.as_ref().map(Recorder::level).unwrap_or(0.0);
                let loudness = recorder.as_ref().map(Recorder::loudness).unwrap_or(0.0);
                let elapsed = recorder
                    .as_ref()
                    .map(|recording| recording.elapsed().as_secs_f32())
                    .unwrap_or(0.0);
                drop(recorder);
                let energy = self.meter.feed(loudness, level);
                self.paint_waveform(painter, rect, pill, energy, elapsed, t);
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
            OverlayMode::Processing => {
                painter.rect_filled(
                    visual.shrink(2.0),
                    egui::CornerRadius::same(20),
                    egui::Color32::from_rgba_unmultiplied(23, 24, 29, 248),
                );
                let time = ui.input(|input| input.time) as f32;
                for index in 0..3 {
                    let pulse =
                        ((time * 5.0 - index as f32 * 0.8).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
                    let center = rect.center() + egui::vec2((index as f32 - 1.0) * 16.0, 0.0);
                    painter.circle_filled(
                        center,
                        3.5 + pulse * 2.5,
                        egui::Color32::from_rgb(126, 145, 255),
                    );
                }
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
            OverlayMode::Error => {
                painter.rect_filled(
                    visual.shrink(2.0),
                    egui::CornerRadius::same(20),
                    egui::Color32::from_rgba_unmultiplied(47, 25, 29, 248),
                );
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "!  Dictation failed",
                    egui::FontId::proportional(14.0),
                    egui::Color32::from_rgb(255, 145, 145),
                );
            }
        }
    }

    /// `t` is the morph progress: at 0 the ribbon is the idle dash (36×5,
    /// idle grey); at 1 it spans the pill in green with the record dot to its
    /// left. `energy` is the smoothed loudness in 0..=1 and sets how far the
    /// ribbon swells; its shape is a fixed profile that drifts slowly so it
    /// stays alive without scrolling.
    fn paint_waveform(
        &self,
        painter: &egui::Painter,
        rect: egui::Rect,
        pill: egui::Rect,
        energy: f32,
        elapsed: f32,
        t: f32,
    ) {
        let dot_radius = 4.0;
        let dot_gap = 10.0;
        let margin = 12.0;
        // Full-size band: from just right of the dot to the right margin. It
        // grows out of the 36-point idle dash, which stays centred until the
        // dot appears.
        let full_left = pill.left() + margin + 2.0 * dot_radius + dot_gap;
        let full_right = pill.right() - margin;
        let full_width = (full_right - full_left).max(36.0);
        let full_center = (full_left + full_right) / 2.0;
        let band_width = emath::lerp(36.0..=full_width, t);
        let band_center = emath::lerp(rect.center().x..=full_center, t);
        let left = band_center - band_width / 2.0;
        let center_y = rect.center().y;
        // Maximum half-thickness, leaving a little breathing room inside the pill.
        let amplitude = (pill.height() / 2.0 - 5.0).max(2.5) * t;
        // Idle dash half-thickness; the ribbon never gets thinner than this so
        // silence still shows a live, gently breathing line.
        let floor = 2.5;

        let steps = (band_width / 1.5).ceil().max(8.0) as usize;
        let mut top = Vec::with_capacity(steps + 1);
        let mut bottom = Vec::with_capacity(steps + 1);
        for step in 0..=steps {
            let u = step as f32 / steps as f32;
            let x = left + u * band_width;
            // Soft ends so the ribbon tapers into the pill instead of stopping.
            let taper = (u * std::f32::consts::PI).sin().powf(0.45);
            // Stationary organic profile: two slow waves of different pitch
            // drifting in opposite directions, normalised to 0.25..=1.
            let tau = std::f32::consts::TAU;
            let profile = 0.625
                + 0.25 * (u * tau * 1.5 + elapsed * 2.2).sin()
                + 0.125 * (u * tau * 3.1 - elapsed * 3.4).sin();
            // Silence breathes slowly so the ribbon still reads as listening.
            let breath = 0.05 + 0.035 * (elapsed * 1.6 + u * 3.0).sin();
            let swell = (energy * profile).max(breath);
            let half = (floor + swell * amplitude * taper).max(floor * t.max(0.3));
            top.push(egui::pos2(x, center_y - half));
            bottom.push(egui::pos2(x, center_y + half));
        }

        // A single solid ribbon, no outline or glow: at the real 40-60 px size a
        // stroked edge and a bloom merge into a fuzzy blob, while a plain fill
        // keeps its silhouette. The colour lerps from the idle dash grey to green.
        let idle_color = egui::Color32::from_rgba_unmultiplied(196, 201, 210, 210);
        let fill_color = idle_color.lerp_to_gamma(egui::Color32::from_rgb(103, 232, 170), t);

        // Filled ribbon: one quad per step between the top and bottom edges.
        let mut mesh = egui::Mesh::default();
        for (a, b) in top.iter().zip(&bottom) {
            mesh.colored_vertex(*a, fill_color);
            mesh.colored_vertex(*b, fill_color);
        }
        for index in 0..steps as u32 {
            let base = index * 2;
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base + 1, base + 3, base + 2);
        }
        painter.add(egui::Shape::mesh(mesh));

        // A 1 px inner highlight just below the top edge gives the ribbon a hint
        // of depth without an outer bloom. Only once the pill is mostly open, so
        // the idle dash stays flat.
        let highlight_alpha = ((t - 0.6) * 2.5).clamp(0.0, 1.0) * 0.35;
        if highlight_alpha > 0.0 {
            let highlight: Vec<egui::Pos2> = top
                .iter()
                .map(|point| egui::pos2(point.x, point.y + 1.0))
                .collect();
            painter.add(egui::Shape::line(
                highlight,
                egui::Stroke::new(
                    1.0,
                    egui::Color32::WHITE.gamma_multiply(highlight_alpha),
                ),
            ));
        }

        // Record dot fades in once the pill is mostly open, just left of the
        // ribbon. It turns amber while the input is clipping.
        let dot_alpha = ((t - 0.5) * 2.0).clamp(0.0, 1.0);
        if dot_alpha > 0.0 {
            let dot_x = pill.left() + margin + dot_radius;
            let dot_color = if self.meter.clipping() {
                egui::Color32::from_rgb(255, 176, 46)
            } else {
                egui::Color32::from_rgb(245, 83, 83)
            };
            painter.circle_filled(
                egui::pos2(dot_x, pill.center().y),
                dot_radius * dot_alpha,
                dot_color.gamma_multiply(dot_alpha),
            );
        }
    }

    fn open_settings(&mut self, ctx: &egui::Context) {
        self.settings_open = true;
        ctx.request_repaint();
    }

    fn set_overlay_mode(&mut self, ctx: &egui::Context, mode: OverlayMode) {
        if self.overlay_mode == OverlayMode::Recording && mode != OverlayMode::Recording {
            self.meter.finish();
        }
        self.overlay_mode = mode;
        ctx.request_repaint();
    }

    /// The window is created at the X11 scale factor winit sees at startup. On
    /// GNOME that can be the DPI computed from the panel's physical size before
    /// `Xft.dpi` is published, so the window ends up larger than
    /// `OVERLAY_WINDOW_SIZE` once egui settles on the real scale. Ask for the
    /// intended size again (and re-centre) whenever the two disagree.
    fn enforce_window_size(&mut self, ui: &egui::Ui) {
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
        if let Some(monitor) = self.monitor {
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(150));
                mumbl_platform::position_overlay(monitor);
            });
        }
        ctx.request_repaint_after(Duration::from_millis(200));
    }
}

/// Restricts the X11 *input* shape of the fixed-size overlay window to the
/// visible pill, so clicks on the transparent margin fall through to whatever
/// is behind the overlay instead of being swallowed by the 196×54 window.
struct InputShape {
    connection: x11rb::rust_connection::RustConnection,
    window: u32,
    last: Option<(i16, i16, u16, u16)>,
}

impl InputShape {
    fn new(cc: &eframe::CreationContext<'_>) -> Option<Self> {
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
    fn apply(&mut self, visual: egui::Rect, pixels_per_point: f32) {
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
fn run_x11_input_events(shared: Arc<Shared>) -> Result<()> {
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
                        | XIEventMask::RAW_BUTTON_RELEASE,
                ],
            }],
        )?
        .check()
        .context("subscribe to XInput2 raw events")?;
    shared.push_to_talk_ready.store(true, Ordering::SeqCst);
    shared.repaint();

    // Snapshot of the chord from the server keymap, taken on chord-key events.
    let chord_down = || -> Result<bool> {
        let keys = connection.query_keymap()?.reply()?.keys;
        let is_down = |keycode: &u8| {
            let byte = usize::from(*keycode / 8);
            let bit = *keycode % 8;
            keys.get(byte).is_some_and(|value| value & (1 << bit) != 0)
        };
        Ok(control_keycodes.iter().any(is_down) && super_keycodes.iter().any(is_down))
    };
    let stop_if_recording = |what: &str| {
        if shared.machine.lock().unwrap().phase() == SessionPhase::Recording
            && let Err(error) = shared.stop_recording()
        {
            shared.set_error(format!("stop {what}: {error:#}"));
        }
    };

    let mut held = false;
    loop {
        let event = connection
            .wait_for_event()
            .context("read X11 input events")?;
        match event {
            Event::XinputRawKeyPress(key) | Event::XinputRawKeyRelease(key)
                if is_chord_key(key.detail) =>
            {
                let down = chord_down()?;
                if down && !held {
                    held = true;
                    if let Err(error) = shared.start_recording() {
                        shared.set_error(format!("start push-to-talk: {error:#}"));
                    }
                } else if !down && held {
                    held = false;
                    stop_if_recording("push-to-talk");
                }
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

fn start_push_to_talk(shared: Arc<Shared>) {
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    if session != "x11" {
        shared.set_error(
            "Hold-to-talk currently needs the desktop Global Shortcuts portal on Wayland. Use the toggle shortcut until the portal is configured.",
        );
        return;
    }
    thread::Builder::new()
        .name("mumbl-x11-input".into())
        .spawn(move || {
            if let Err(error) = run_x11_input_events(shared.clone()) {
                shared.push_to_talk_ready.store(false, Ordering::SeqCst);
                shared.mouse_release_pending.store(false, Ordering::SeqCst);
                shared.set_error(format!("push-to-talk unavailable: {error:#}"));
            }
        })
        .expect("spawn X11 input thread");
}

fn load_config() -> Result<UserConfig> {
    let path = mumbl_platform::config_path();
    if !path.is_file() {
        return Ok(UserConfig::default());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn save_config(config: &UserConfig) -> Result<()> {
    let path = mumbl_platform::config_path();
    fs::create_dir_all(path.parent().context("config path has no parent")?)?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(config)?)?;
    fs::rename(temporary, path)?;
    Ok(())
}

fn start_control_server(shared: Arc<Shared>) -> Result<()> {
    mumbl_platform::ensure_runtime_dir()?;
    let socket = mumbl_platform::socket_path();
    if socket.exists() {
        if UnixStream::connect(&socket).is_ok() {
            bail!("another Mumbl instance is already running")
        }
        fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    }
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let shared = shared.clone();
            thread::spawn(move || {
                let _ = handle_client(stream, shared);
            });
        }
    });
    Ok(())
}

fn handle_client(mut stream: UnixStream, shared: Arc<Shared>) -> Result<()> {
    let mut line = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut line)?;
    let command: ControlCommand = serde_json::from_str(&line)?;
    let result = match command {
        ControlCommand::Toggle => shared.toggle(),
        ControlCommand::Start => shared.start_recording(),
        ControlCommand::Stop => shared.stop_recording(),
        ControlCommand::Cancel => {
            shared.cancel();
            Ok(())
        }
        ControlCommand::CopyLast => shared.copy_last(),
        ControlCommand::Show => {
            shared.show_settings_requested.store(true, Ordering::SeqCst);
            if let Some(ctx) = shared.context.lock().unwrap().as_ref() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.request_repaint();
            }
            Ok(())
        }
        ControlCommand::Status => Ok(()),
    };
    let phase = shared.machine.lock().unwrap().phase();
    let response = match result {
        Ok(()) => ControlResponse {
            ok: true,
            message: format!("{phase:?}: {}", shared.status.lock().unwrap()),
            phase: Some(phase),
        },
        Err(error) => ControlResponse {
            ok: false,
            message: format!("{error:#}"),
            phase: Some(phase),
        },
    };
    serde_json::to_writer(&mut stream, &response)?;
    stream.write_all(b"\n")?;
    Ok(())
}
