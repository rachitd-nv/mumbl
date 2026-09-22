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
                settings_page: SettingsPage::Overview,
                settings_cache: SettingsCache::default(),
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
                            drop(machine);
                            shared.set_status(
                                match target.as_ref().and_then(|t| t.app_name.as_deref()) {
                                    Some(app) => format!("Sent to {app}."),
                                    None => "Pasted into the focused field.".to_owned(),
                                },
                            );
                            shared.mark_dictated();
                        }
                        mumbl_platform::DeliveryOutcome::ManualRequired => shared.set_status(
                            "Automatic paste is unavailable here; the transcript is on the clipboard.",
                        ),
                    }
                } else {
                    *shared.focus_target.lock().unwrap() = None;
                    mumbl_platform::copy_text(&transcript.cleaned)?;
                    shared.set_status("Copied to the clipboard.");
                    shared.mark_dictated();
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

    /// Records the first successful dictation so Settings can stop leading
    /// with the tutorial.
    fn mark_dictated(&self) {
        let mut config = self.config.lock().unwrap();
        if !config.has_dictated {
            config.has_dictated = true;
            let _ = save_config(&config);
        }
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
    settings_page: SettingsPage,
    settings_cache: SettingsCache,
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
/// how thick it is. Loudness follows a short attack and a longer release so
/// the ribbon swells and settles like breath instead of snapping like a VU
/// meter; the ribbon's tips are tinted amber while clipping.
struct LevelMeter {
    /// Envelope-followed loudness in 0..=1.
    smoothed: f32,
    /// Accumulated drift phase of the ribbon profile, advanced faster while
    /// the smoothed loudness is high.
    phase: f32,
    /// Recent loudness ceiling used to normalise the display, so speech
    /// reaches the top of the ribbon regardless of microphone gain. Kept
    /// across recordings so a fresh session does not start at the floor.
    ceiling: f32,
    /// When the current recording started; the first moments are gated.
    started: Instant,
    last_tick: Instant,
    /// Until when the ribbon shows the clipping tint.
    clipping_until: Option<Instant>,
    active: bool,
}

impl LevelMeter {
    /// Time for the displayed level to rise by about two thirds. Short enough
    /// that each syllable lands on screen as you say it.
    const ATTACK_SECS: f32 = 0.05;
    /// Time for the displayed level to fall by about two thirds.
    const RELEASE_SECS: f32 = 0.25;
    /// Drift speed of the ribbon's profile in radians per second at silence
    /// and the extra speed added at full loudness, so the shape stirs when
    /// you speak and settles when you pause.
    const DRIFT_IDLE: f32 = 1.6;
    const DRIFT_VOICE: f32 = 9.0;
    /// The display ceiling never drops below this, so room noise and quiet
    /// hums cannot be stretched to full scale.
    const CEILING_MIN: f32 = 0.7;
    /// The ceiling follows louder passages with this time constant instead of
    /// jumping, so a key click or a cough does not become the new full scale;
    /// only sound that lasts does.
    const CEILING_ATTACK_SECS: f32 = 0.3;
    /// The audio crate already blanks the meter for the first 150 ms of
    /// captured audio (the stream's start-up burst). This wall-clock gate
    /// covers the remaining case: the audible Super+Ctrl key click or mouse
    /// button, which lands a moment after capture opens. Input is muted for
    /// `GATE_MUTE_SECS` and then fades in over `GATE_FADE_SECS`.
    const GATE_MUTE_SECS: f32 = 0.15;
    const GATE_FADE_SECS: f32 = 0.25;
    /// Time for the ceiling to relax two thirds of the way back toward
    /// `CEILING_MIN` after a loud passage.
    const CEILING_RELEASE_SECS: f32 = 4.0;
    /// Peak at or above this is treated as clipping.
    const CLIP_PEAK: f32 = 0.95;
    const CLIP_HOLD: Duration = Duration::from_millis(400);

    fn new() -> Self {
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
    fn finish(&mut self) {
        self.active = false;
    }

    /// Feeds the latest loudness and peak and returns the display energy in
    /// 0..=1: the smoothed loudness normalised by a slowly relaxing ceiling
    /// (an automatic gain), then lifted so mid-level speech already shows.
    fn feed(&mut self, loudness: f32, peak: f32) -> f32 {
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

    fn phase(&self) -> f32 {
        self.phase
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
            Self::Recording => egui::vec2(116.0, 40.0),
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
        let settings_viewport = egui::ViewportId::from_hash_of("mumbl-settings");
        let close_settings = ctx.show_viewport_immediate(
            settings_viewport,
            egui::ViewportBuilder::default()
                .with_title("Mumbl Settings")
                .with_inner_size([780.0, 640.0])
                .with_min_inner_size([620.0, 480.0])
                .with_decorations(true)
                .with_resizable(true)
                .with_transparent(false)
                .with_close_button(false)
                .with_taskbar(true),
            |ui, _class| {
                if ui.input(|input| input.viewport().close_requested()) {
                    ctx.send_viewport_cmd_to(settings_viewport, egui::ViewportCommand::CancelClose);
                    return true;
                }
                self.settings_ui(ui, &ctx, phase)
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
                let radius = (pill_size.y / 2.0).min(24.0) as u8;
                painter.rect_filled(
                    pill,
                    egui::CornerRadius::same(radius),
                    egui::Color32::from_rgba_unmultiplied(23, 24, 29, 248).gamma_multiply(t),
                );
                Self::paint_pill_border(painter, pill, radius, t);
                let recorder = self.shared.recorder.lock().unwrap();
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
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
            OverlayMode::Processing => {
                painter.rect_filled(
                    visual.shrink(2.0),
                    egui::CornerRadius::same(20),
                    egui::Color32::from_rgba_unmultiplied(23, 24, 29, 248),
                );
                Self::paint_pill_border(painter, visual.shrink(2.0), 20, 1.0);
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
                Self::paint_pill_border(painter, visual.shrink(2.0), 20, 1.0);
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
    /// idle grey); at 1 it spans the pill in green.
    /// `energy` is the smoothed loudness in 0..=1 and sets how far the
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
        // The ribbon is the only recording indicator: no record dot, so red
        // never competes with the green and the pill can hug the content.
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
        let steps = (band_width / 1.5).ceil().max(8.0) as usize;
        let phase = self.meter.phase();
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
        // keeps its silhouette. The colour lerps from the idle dash grey to green.
        let idle_color = egui::Color32::from_rgba_unmultiplied(196, 201, 210, 210);
        let mint = egui::Color32::from_rgb(103, 232, 170);
        // The ribbon brightens toward a pale mint as you speak, so loudness
        // shows as light as well as size.
        let lit = mint.lerp_to_gamma(
            egui::Color32::from_rgb(190, 255, 224),
            (energy * 1.2).clamp(0.0, 1.0) * 0.6,
        );
        let fill_color = idle_color.lerp_to_gamma(lit, t);
        // While the input clips, the tips of the ribbon warm to amber. The tint
        // is strongest at the ends and fades to nothing at the centre, so the
        // ribbon itself carries the warning instead of a second shape.
        let clip_color = egui::Color32::from_rgb(255, 176, 46);
        let clipping = self.meter.clipping();

        // Filled ribbon: one quad per step between the top and bottom edges.
        let fill = |top: &[egui::Pos2], bottom: &[egui::Pos2], base_color: egui::Color32| {
            let mut mesh = egui::Mesh::default();
            for (index, (a, b)) in top.iter().zip(bottom).enumerate() {
                let color = if clipping {
                    let u = index as f32 / steps as f32;
                    let toward_tip = ((u - 0.5).abs() * 2.0).powi(2);
                    base_color.lerp_to_gamma(clip_color, toward_tip * t)
                } else {
                    base_color
                };
                mesh.colored_vertex(*a, color);
                mesh.colored_vertex(*b, color);
            }
            for index in 0..steps as u32 {
                let base = index * 2;
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base + 1, base + 3, base + 2);
            }
            egui::Shape::mesh(mesh)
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
                .map(|point| egui::pos2(point.x, point.y + 1.0))
                .collect();
            painter.add(egui::Shape::line(
                highlight,
                egui::Stroke::new(1.0, egui::Color32::WHITE.gamma_multiply(highlight_alpha)),
            ));
        }
    }

    /// Hairline inside the pill edge so the capsule reads on both dark
    /// wallpapers (where the fill nearly vanishes) and light ones (where it
    /// would otherwise be a hard black slab).
    ///
    /// The line is exactly one device pixel wide and centred on pixel centres,
    /// so on fractional scales (1.25, 1.5) it stays crisp instead of smearing
    /// across two pixels.
    fn paint_pill_border(painter: &egui::Painter, pill: egui::Rect, radius: u8, alpha: f32) {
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

// ---------------------------------------------------------------------------
// Settings window
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Overview,
    Audio,
    Model,
    Text,
    Diagnostics,
}

impl SettingsPage {
    const ALL: [Self; 5] = [
        Self::Overview,
        Self::Audio,
        Self::Model,
        Self::Text,
        Self::Diagnostics,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Audio => "Audio",
            Self::Model => "Model",
            Self::Text => "Text",
            Self::Diagnostics => "Diagnostics",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::Overview => "Dictation state, controls, and your last transcript.",
            Self::Audio => "Which microphone Mumbl listens to and how it segments speech.",
            Self::Model => "The local Whisper model used for recognition.",
            Self::Text => "How the transcript is delivered and cleaned up.",
            Self::Diagnostics => "What this desktop session supports.",
        }
    }
}

/// System queries shown in Settings are refreshed on a timer rather than every
/// frame; each one spawns a process.
#[derive(Default)]
struct SettingsCache {
    sources: Vec<mumbl_platform::AudioSource>,
    default_source: Option<String>,
    report: Option<mumbl_platform::CapabilityReport>,
    refreshed: Option<Instant>,
}

impl SettingsCache {
    const TTL: Duration = Duration::from_secs(4);

    fn refresh_if_stale(&mut self) {
        if self.refreshed.is_none_or(|at| at.elapsed() > Self::TTL) {
            self.refresh();
        }
    }

    fn refresh(&mut self) {
        let report = mumbl_platform::doctor();
        self.sources = report
            .audio_sources
            .iter()
            .filter(|source| !source.monitor)
            .cloned()
            .collect();
        self.default_source = mumbl_platform::default_audio_source_name();
        self.report = Some(report);
        self.refreshed = Some(Instant::now());
    }
}

mod theme {
    use eframe::egui::Color32;

    pub const WINDOW: Color32 = Color32::from_rgb(17, 18, 22);
    pub const SIDEBAR: Color32 = Color32::from_rgb(22, 23, 28);
    pub const CARD: Color32 = Color32::from_rgb(29, 31, 37);
    pub const CARD_STROKE: Color32 = Color32::from_rgb(44, 47, 56);
    pub const FIELD: Color32 = Color32::from_rgb(38, 41, 49);
    pub const FIELD_HOVER: Color32 = Color32::from_rgb(48, 52, 62);
    pub const TEXT: Color32 = Color32::from_rgb(230, 233, 238);
    pub const MUTED: Color32 = Color32::from_rgb(146, 152, 165);
    pub const ACCENT: Color32 = Color32::from_rgb(103, 232, 170);
    pub const ACCENT_INK: Color32 = Color32::from_rgb(12, 34, 26);
    pub const DANGER: Color32 = Color32::from_rgb(245, 83, 83);
    pub const INFO: Color32 = Color32::from_rgb(126, 145, 255);
    pub const WARN: Color32 = Color32::from_rgb(255, 176, 46);
}

fn apply_settings_style(style: &mut egui::Style) {
    use egui::{FontFamily, FontId, TextStyle};
    let visuals = &mut style.visuals;
    visuals.dark_mode = true;
    visuals.panel_fill = theme::WINDOW;
    visuals.window_fill = theme::WINDOW;
    visuals.extreme_bg_color = theme::FIELD;
    visuals.faint_bg_color = theme::CARD;
    visuals.override_text_color = Some(theme::TEXT);
    visuals.selection.bg_fill = theme::ACCENT.gamma_multiply(0.35);
    visuals.selection.stroke = egui::Stroke::new(1.0, theme::ACCENT);
    visuals.hyperlink_color = theme::ACCENT;
    let radius = egui::CornerRadius::same(8);
    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
        &mut visuals.widgets.noninteractive,
    ] {
        widget.corner_radius = radius;
        widget.bg_stroke = egui::Stroke::new(1.0, theme::CARD_STROKE);
        widget.fg_stroke.color = theme::TEXT;
        widget.expansion = 0.0;
    }
    visuals.widgets.noninteractive.bg_fill = theme::CARD;
    visuals.widgets.noninteractive.weak_bg_fill = theme::CARD;
    visuals.widgets.noninteractive.fg_stroke.color = theme::TEXT;
    visuals.widgets.inactive.bg_fill = theme::FIELD;
    visuals.widgets.inactive.weak_bg_fill = theme::FIELD;
    visuals.widgets.hovered.bg_fill = theme::FIELD_HOVER;
    visuals.widgets.hovered.weak_bg_fill = theme::FIELD_HOVER;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, theme::MUTED.gamma_multiply(0.6));
    visuals.widgets.active.bg_fill = theme::FIELD_HOVER;
    visuals.widgets.active.weak_bg_fill = theme::FIELD_HOVER;
    visuals.widgets.open.bg_fill = theme::FIELD_HOVER;
    visuals.widgets.open.weak_bg_fill = theme::FIELD_HOVER;

    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(14.0, 7.0);
    style.spacing.interact_size.y = 32.0;
    style.spacing.combo_width = 280.0;
    style.spacing.icon_width = 18.0;
    style.spacing.icon_width_inner = 10.0;
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(24.0, FontFamily::Proportional),
    );
    style
        .text_styles
        .insert(TextStyle::Body, FontId::new(14.5, FontFamily::Proportional));
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(14.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new(12.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(13.5, FontFamily::Monospace),
    );
}

fn card<R>(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(egui::Stroke::new(1.0, theme::CARD_STROKE))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(18, 16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui)
        })
        .inner
}

fn card_title(ui: &mut egui::Ui, title: &str) {
    ui.label(egui::RichText::new(title).size(16.5).strong());
    ui.add_space(4.0);
}

fn muted(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text.into()).color(theme::MUTED)
}

fn hairline(ui: &mut egui::Ui) {
    ui.add_space(6.0);
    let rect = ui.available_rect_before_wrap();
    let y = rect.top();
    ui.painter().hline(
        rect.x_range(),
        y,
        egui::Stroke::new(1.0, theme::CARD_STROKE),
    );
    ui.add_space(8.0);
}

/// A settings row: title and description on the left, a control on the right.
fn setting_row<R>(
    ui: &mut egui::Ui,
    title: &str,
    description: &str,
    control: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    ui.horizontal(|ui| {
        let control_width = 300.0_f32.min(ui.available_width() * 0.42);
        let text_width = (ui.available_width() - control_width - 16.0).max(160.0);
        ui.vertical(|ui| {
            ui.set_width(text_width);
            ui.label(egui::RichText::new(title).size(14.5));
            if !description.is_empty() {
                ui.add(egui::Label::new(muted(description).size(13.0)).wrap());
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control)
            .inner
    })
    .inner
}

/// A small tinted pill with fixed size; safe inside any layout.
fn chip(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(12.0), color);
    let padding = egui::vec2(9.0, 3.5);
    let (rect, _) = ui.allocate_exact_size(galley.size() + padding * 2.0, egui::Sense::hover());
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(255),
        color.gamma_multiply(0.16),
        egui::Stroke::new(1.0, color.gamma_multiply(0.55)),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.min + padding, galley, color);
}

/// A keyboard-key style badge.
fn key_cap(ui: &mut egui::Ui, text: &str) {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::monospace(12.5), theme::TEXT);
    let padding = egui::vec2(7.0, 3.0);
    let (rect, _) = ui.allocate_exact_size(galley.size() + padding * 2.0, egui::Sense::hover());
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(6),
        theme::FIELD,
        egui::Stroke::new(1.0, theme::CARD_STROKE),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.min + padding, galley, theme::TEXT);
}

/// An animated on/off switch. Returns true when toggled this frame.
fn toggle(ui: &mut egui::Ui, on: &mut bool) -> bool {
    let size = egui::vec2(42.0, 24.0);
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    let mut changed = false;
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
        changed = true;
    }
    let t = ui.ctx().animate_bool(response.id, *on);
    let track = theme::FIELD_HOVER.lerp_to_gamma(theme::ACCENT, t);
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(255),
        track,
        egui::Stroke::new(1.0, theme::CARD_STROKE.gamma_multiply(1.0 - t)),
        egui::StrokeKind::Inside,
    );
    let radius = rect.height() / 2.0 - 3.0;
    let x = emath::lerp(
        (rect.left() + radius + 3.0)..=(rect.right() - radius - 3.0),
        t,
    );
    let knob = theme::TEXT.lerp_to_gamma(theme::ACCENT_INK, t);
    ui.painter()
        .circle_filled(egui::pos2(x, rect.center().y), radius, knob);
    changed
}

fn primary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    let fill = if enabled {
        theme::ACCENT
    } else {
        theme::ACCENT.gamma_multiply(0.35)
    };
    ui.add_enabled(
        enabled,
        egui::Button::new(egui::RichText::new(text).color(theme::ACCENT_INK).strong())
            .fill(fill)
            .stroke(egui::Stroke::NONE)
            .corner_radius(egui::CornerRadius::same(8))
            .min_size(egui::vec2(0.0, 34.0)),
    )
}

fn quiet_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(text)
            .min_size(egui::vec2(0.0, 34.0))
            .corner_radius(egui::CornerRadius::same(8)),
    )
}

/// A painted check mark or exclamation mark; the default font has neither glyph.
fn status_mark(ui: &mut egui::Ui, ok: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 20.0), egui::Sense::hover());
    let c = rect.center();
    if ok {
        let stroke = egui::Stroke::new(2.0, theme::ACCENT);
        ui.painter().line_segment(
            [c + egui::vec2(-5.5, 0.5), c + egui::vec2(-1.5, 4.5)],
            stroke,
        );
        ui.painter().line_segment(
            [c + egui::vec2(-1.5, 4.5), c + egui::vec2(6.0, -4.5)],
            stroke,
        );
    } else {
        let stroke = egui::Stroke::new(2.0, theme::WARN);
        ui.painter().line_segment(
            [c + egui::vec2(0.0, -6.0), c + egui::vec2(0.0, 1.5)],
            stroke,
        );
        ui.painter()
            .circle_filled(c + egui::vec2(0.0, 5.5), 1.4, theme::WARN);
    }
}

fn phase_presentation(phase: SessionPhase) -> (&'static str, egui::Color32) {
    match phase {
        SessionPhase::Recording => ("Recording", theme::DANGER),
        SessionPhase::Finalizing | SessionPhase::Transcribing | SessionPhase::Transforming => {
            ("Processing", theme::INFO)
        }
        SessionPhase::Ready | SessionPhase::DeliveryAttempted => ("Delivered", theme::ACCENT),
        SessionPhase::Error => ("Failed", theme::WARN),
        SessionPhase::Cancelled => ("Cancelled", theme::MUTED),
        SessionPhase::Idle => ("Idle", theme::MUTED),
    }
}

impl MumblApp {
    /// Draws the whole Settings window. Returns true when it should close.
    fn settings_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, phase: SessionPhase) -> bool {
        apply_settings_style(ui.style_mut());
        ui.painter().rect_filled(ui.max_rect(), 0.0, theme::WINDOW);
        self.settings_cache.refresh_if_stale();

        egui::Panel::left("mumbl-settings-nav")
            .exact_size(196.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::SIDEBAR)
                    .inner_margin(egui::Margin::symmetric(14, 18)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Mumbl").size(22.0).strong());
                    ui.add_space(4.0);
                    ui.label(muted(format!("v{}", env!("CARGO_PKG_VERSION"))).size(12.0));
                });
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    ui.label(muted("Offline dictation").size(12.5));
                });
                ui.add_space(18.0);
                for page in SettingsPage::ALL {
                    let selected = self.settings_page == page;
                    let text = egui::RichText::new(page.title())
                        .size(14.5)
                        .color(if selected { theme::TEXT } else { theme::MUTED });
                    let button = egui::Button::new(if selected { text.strong() } else { text })
                        .fill(if selected {
                            theme::ACCENT.gamma_multiply(0.14)
                        } else {
                            egui::Color32::TRANSPARENT
                        })
                        .stroke(egui::Stroke::NONE)
                        .corner_radius(egui::CornerRadius::same(8))
                        .min_size(egui::vec2(ui.available_width(), 34.0));
                    let response = ui.add(button);
                    if selected {
                        let bar = egui::Rect::from_min_size(
                            response.rect.left_top() + egui::vec2(0.0, 9.0),
                            egui::vec2(3.0, response.rect.height() - 18.0),
                        );
                        ui.painter()
                            .rect_filled(bar, egui::CornerRadius::same(2), theme::ACCENT);
                    }
                    if response.clicked() {
                        self.settings_page = page;
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.add_space(2.0);
                    // Quit is deliberately quiet: it is always on screen, so it
                    // must not shout. The title bar already closes the window.
                    let quit = ui.add(
                        egui::Button::new(muted("Quit Mumbl").size(13.5))
                            .fill(egui::Color32::TRANSPARENT)
                            .stroke(egui::Stroke::NONE)
                            .min_size(egui::vec2(0.0, 30.0)),
                    );
                    if quit.clicked() {
                        ctx.send_viewport_cmd_to(
                            egui::ViewportId::ROOT,
                            egui::ViewportCommand::Close,
                        );
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::WINDOW)
                    .inner_margin(egui::Margin::symmetric(28, 24)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let page = self.settings_page;
                        ui.label(egui::RichText::new(page.title()).size(24.0).strong());
                        ui.label(muted(page.subtitle()));
                        ui.add_space(16.0);
                        match page {
                            SettingsPage::Overview => self.settings_overview(ui, phase),
                            SettingsPage::Audio => self.settings_audio(ui),
                            SettingsPage::Model => self.settings_model(ui),
                            SettingsPage::Text => self.settings_text(ui),
                            SettingsPage::Diagnostics => self.settings_diagnostics(ui),
                        }
                        ui.add_space(12.0);
                    });
            });
        false
    }

    fn save_config_or_report(&self, config: &UserConfig) {
        if let Err(error) = save_config(config) {
            self.shared.set_error(format!("save settings: {error:#}"));
        }
    }

    fn settings_overview(&mut self, ui: &mut egui::Ui, phase: SessionPhase) {
        let recording = phase == SessionPhase::Recording;
        let processing = matches!(
            phase,
            SessionPhase::Finalizing | SessionPhase::Transcribing | SessionPhase::Transforming
        );
        card(ui, |ui| {
            let (label, color) = phase_presentation(phase);
            ui.horizontal(|ui| {
                chip(ui, label, color);
                ui.add(egui::Label::new(muted(self.shared.status.lock().unwrap().clone())).wrap());
            });
            if recording {
                let recorder = self.shared.recorder.lock().unwrap();
                let loudness = recorder.as_ref().map(Recorder::loudness).unwrap_or(0.0);
                let elapsed = recorder
                    .as_ref()
                    .map(|recording| recording.elapsed().as_secs_f32())
                    .unwrap_or(0.0);
                drop(recorder);
                ui.add_space(8.0);
                ui.add(
                    egui::ProgressBar::new(loudness)
                        .fill(theme::ACCENT)
                        .desired_height(8.0)
                        .corner_radius(egui::CornerRadius::same(4)),
                );
                ui.label(muted(format!("Microphone level · {elapsed:.1} s")).size(12.5));
                ui.ctx().request_repaint_after(Duration::from_millis(66));
            }
            if let Some(error) = self.shared.error.lock().unwrap().clone() {
                ui.add_space(10.0);
                egui::Frame::new()
                    .fill(theme::DANGER.gamma_multiply(0.10))
                    .stroke(egui::Stroke::new(1.0, theme::DANGER.gamma_multiply(0.4)))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Label::new(egui::RichText::new(error).color(theme::DANGER))
                                    .wrap(),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("Dismiss").clicked() {
                                        *self.shared.error.lock().unwrap() = None;
                                    }
                                },
                            );
                        });
                    });
            }
            hairline(ui);
            ui.horizontal(|ui| {
                // One primary action. Cancel only exists while there is
                // something to cancel.
                if recording {
                    if primary_button(ui, "Stop and transcribe", true).clicked()
                        && let Err(error) = self.shared.stop_recording()
                    {
                        self.shared.set_error(format!("{error:#}"));
                    }
                    if quiet_button(ui, "Cancel").clicked() {
                        self.shared.cancel();
                    }
                } else if processing {
                    primary_button(ui, "Transcribing…", false);
                    if quiet_button(ui, "Cancel").clicked() {
                        self.shared.cancel();
                    }
                } else if primary_button(ui, "Start recording", true).clicked()
                    && let Err(error) = self.shared.start_recording()
                {
                    self.shared.set_error(format!("{error:#}"));
                }
            });
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            let transcript = self.shared.machine.lock().unwrap().last().cloned();
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Last transcript").size(16.5).strong());
                if transcript.is_some() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if quiet_button(ui, "Copy").clicked()
                            && let Err(error) = self.shared.copy_last()
                        {
                            self.shared.set_error(format!("{error:#}"));
                        }
                    });
                }
            });
            ui.add_space(4.0);
            match transcript {
                Some(transcript) => {
                    let mut cleaned = transcript.cleaned;
                    ui.add(
                        egui::TextEdit::multiline(&mut cleaned)
                            .desired_rows(5)
                            .desired_width(f32::INFINITY)
                            .interactive(false),
                    );
                    ui.collapsing(muted("Raw transcript").size(13.0), |ui| {
                        ui.add(egui::Label::new(muted(transcript.raw)).wrap());
                    });
                }
                None => {
                    ui.label(muted("Nothing transcribed yet in this session."));
                }
            }
        });
        ui.add_space(14.0);

        let has_dictated = self.shared.config.lock().unwrap().has_dictated;
        card(ui, |ui| {
            egui::CollapsingHeader::new(egui::RichText::new("How to dictate").size(16.5).strong())
                .default_open(!has_dictated)
                .show_unindented(ui, |ui| {
                    ui.add_space(4.0);
                    let steps = [
                        "Focus the text field you want to fill.",
                        "Hold the chord below while speaking. Super is the Windows-logo key.",
                        "Release either key. Mumbl transcribes and pastes into the same field.",
                    ];
                    for (index, text) in steps.iter().enumerate() {
                        ui.horizontal_top(|ui| {
                            ui.add_sized(
                                egui::vec2(16.0, 20.0),
                                egui::Label::new(
                                    muted(format!("{}", index + 1)).size(13.0).strong(),
                                ),
                            );
                            ui.add(egui::Label::new(*text).wrap());
                        });
                        if index == 1 {
                            ui.horizontal(|ui| {
                                ui.add_space(26.0);
                                key_cap(ui, "Super");
                                ui.label(muted("+"));
                                key_cap(ui, "Ctrl");
                            });
                        }
                    }
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            muted("You can also press and hold the dash at the bottom of the screen while you talk. Automatic paste never presses Enter.")
                                .size(13.0),
                        )
                        .wrap(),
                    );
                });
        });
    }

    fn settings_audio(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_title(ui, "Microphone");
            let sources = self.settings_cache.sources.clone();
            let current = self.shared.config.lock().unwrap().microphone.clone();
            let mut next = current.clone();
            let default_label = self
                .settings_cache
                .default_source
                .as_deref()
                .and_then(|name| sources.iter().find(|source| source.name == name))
                .map(|source| format!("System default · {}", source.description))
                .unwrap_or_else(|| "System default".to_owned());
            let selected_label = current
                .as_deref()
                .and_then(|name| sources.iter().find(|source| source.name == name))
                .map(|source| source.description.clone())
                .unwrap_or_else(|| default_label.clone());
            ui.label("Input device");
            ui.add_space(2.0);
            // Full width: device names differ only in their tail, so nothing
            // may be truncated here.
            egui::ComboBox::from_id_salt("microphone")
                .selected_text(selected_label)
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut next, None, &default_label);
                    for source in &sources {
                        ui.selectable_value(
                            &mut next,
                            Some(source.name.clone()),
                            &source.description,
                        );
                    }
                });
            if next != current {
                let mut config = self.shared.config.lock().unwrap();
                config.microphone = next;
                let snapshot = config.clone();
                drop(config);
                self.save_config_or_report(&snapshot);
            }
            ui.add_space(4.0);
            ui.label(
                muted(format!(
                    "{} microphone{} detected. Following the system default means Mumbl switches when you plug in a headset.",
                    sources.len(),
                    if sources.len() == 1 { "" } else { "s" }
                ))
                .size(12.5),
            );
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Recognition timing");
            let mut config = self.shared.config.lock().unwrap().clone();
            let changed = setting_row(
                ui,
                "Transcribe while recording",
                "Finished phrases are recognised during natural pauses, so only the last phrase is left to process when you release.",
                |ui| toggle(ui, &mut config.streaming),
            );
            if changed {
                *self.shared.config.lock().unwrap() = config.clone();
                self.save_config_or_report(&config);
            }
            hairline(ui);
            let vad = mumbl_asr::installed_vad_model().is_some();
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Voice activity detection").size(14.5));
                if vad {
                    chip(ui, "Installed", theme::ACCENT);
                } else {
                    chip(ui, "Not installed", theme::WARN);
                }
            });
            ui.add(
                egui::Label::new(
                    muted(if vad {
                        "Silero trims leading and trailing silence and returns nothing for silent recordings."
                    } else {
                        "Install Silero to trim silence and avoid phantom phrases."
                    })
                    .size(13.0),
                )
                .wrap(),
            );
            if !vad {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(muted("Run").size(13.0));
                    key_cap(ui, "mumblctl install-model silero-vad");
                });
            }
        });
    }

    fn settings_model(&mut self, ui: &mut egui::Ui) {
        let model = self.shared.config.lock().unwrap().model.clone();
        let installing = self.shared.model_installing.load(Ordering::SeqCst);
        card(ui, |ui| {
            ui.add(
                egui::Label::new(muted(
                    "Larger models recognise names, punctuation, and long phrases more reliably. Models download once and stay on this machine.",
                ))
                .wrap(),
            );
            ui.add_space(8.0);
            let mut remove: Option<&'static str> = None;
            for profile in mumbl_asr::MODEL_PROFILES.iter() {
                let installed = mumbl_asr::model_path(profile.name).is_file();
                let active = model == profile.name;
                // The active row carries the accent; everything else stays quiet.
                let frame = egui::Frame::new()
                    .fill(if active {
                        theme::ACCENT.gamma_multiply(0.08)
                    } else {
                        egui::Color32::TRANSPARENT
                    })
                    .stroke(if active {
                        egui::Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.35))
                    } else {
                        egui::Stroke::NONE
                    })
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(12, 10));
                let requested = frame
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let control_width = 210.0;
                            ui.vertical(|ui| {
                                ui.set_width(
                                    (ui.available_width() - control_width - 12.0).max(160.0),
                                );
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(profile.label).size(15.0).strong(),
                                    );
                                    if active {
                                        chip(ui, "Active", theme::ACCENT);
                                    } else if profile.recommended {
                                        chip(ui, "Recommended", theme::INFO);
                                    }
                                    chip(
                                        ui,
                                        if profile.multilingual {
                                            "Any language"
                                        } else {
                                            "English only"
                                        },
                                        theme::MUTED,
                                    );
                                });
                                ui.add(
                                    egui::Label::new(
                                        muted(format!(
                                            "{} · {} · {}",
                                            profile.name,
                                            profile.approximate_size,
                                            profile.description
                                        ))
                                        .size(13.0),
                                    )
                                    .wrap(),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if active {
                                    chip(ui, "In use", theme::ACCENT);
                                    false
                                } else if installed {
                                    let use_it = quiet_button(ui, "Use").clicked();
                                    let remove_it = ui
                                        .add(
                                            egui::Button::new(muted("Remove").size(13.5))
                                                .fill(egui::Color32::TRANSPARENT)
                                                .stroke(egui::Stroke::NONE)
                                                .min_size(egui::vec2(0.0, 34.0)),
                                        )
                                        .on_hover_text(format!(
                                            "Delete the {} file from this machine",
                                            profile.approximate_size
                                        ))
                                        .clicked();
                                    if remove_it {
                                        remove = Some(profile.name);
                                    }
                                    use_it
                                } else {
                                    ui.add_enabled(
                                        !installing,
                                        egui::Button::new(if installing {
                                            "Waiting…"
                                        } else {
                                            "Download"
                                        })
                                        .min_size(egui::vec2(0.0, 34.0))
                                        .corner_radius(egui::CornerRadius::same(8)),
                                    )
                                    .clicked()
                                }
                            })
                            .inner
                        })
                        .inner
                    })
                    .inner;
                if requested {
                    self.request_model(profile, installed);
                }
                ui.add_space(2.0);
            }
            if let Some(name) = remove {
                match mumbl_asr::remove_model(name) {
                    Ok(()) => self.shared.set_status(format!("Removed {name}.")),
                    Err(error) => self.shared.set_error(format!("remove model: {error:#}")),
                }
            }
            if installing {
                hairline(ui);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(muted("Downloading and verifying the selected model…"));
                });
            }
            let reclaimable: u64 = mumbl_asr::MODEL_PROFILES
                .iter()
                .filter(|profile| profile.name != model)
                .filter_map(|profile| mumbl_asr::installed_model_size(profile.name))
                .sum();
            if reclaimable > 0 {
                ui.add_space(6.0);
                ui.label(
                    muted(format!(
                        "{} MB of installed models are not in use.",
                        reclaimable / 1_000_000
                    ))
                    .size(12.5),
                );
            }
        });
    }

    fn request_model(&self, profile: &mumbl_asr::ModelProfile, installed: bool) {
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
                    Ok(()) => shared.set_status(format!("{selected} is installed and active.")),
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

    fn settings_text(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_title(ui, "Delivery");
            let mut config = self.shared.config.lock().unwrap().clone();
            let changed = setting_row(
                ui,
                "Paste automatically",
                "Pastes into the field that was focused when you started. Never presses Enter. When off, the transcript is copied to the clipboard instead.",
                |ui| toggle(ui, &mut config.automatic_delivery),
            );
            if changed {
                *self.shared.config.lock().unwrap() = config.clone();
                self.save_config_or_report(&config);
            }
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Phrase replacements");
            ui.add(
                egui::Label::new(muted(
                    "Literal replacements applied in order after recognition. The raw transcript is kept alongside.",
                ))
                .wrap(),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let width = ((ui.available_width() - 140.0) / 2.0).max(120.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.replacement_from)
                        .hint_text("Heard phrase")
                        .desired_width(width)
                        .margin(egui::Margin::symmetric(10, 8)),
                );
                ui.label(muted("to"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.replacement_to)
                        .hint_text("Replace with")
                        .desired_width(width)
                        .margin(egui::Margin::symmetric(10, 8)),
                );
                if primary_button(ui, "Add", !self.replacement_from.trim().is_empty()).clicked() {
                    let mut config = self.shared.config.lock().unwrap();
                    config.replacements.push(mumbl_core::Replacement {
                        from: self.replacement_from.clone(),
                        to: self.replacement_to.clone(),
                    });
                    let snapshot = config.clone();
                    drop(config);
                    self.save_config_or_report(&snapshot);
                    self.replacement_from.clear();
                    self.replacement_to.clear();
                }
            });
            let replacements = self.shared.config.lock().unwrap().replacements.clone();
            if replacements.is_empty() {
                ui.add_space(6.0);
                ui.label(muted("No replacements yet.").size(13.0));
            }
            let mut remove_index = None;
            for (index, replacement) in replacements.iter().enumerate() {
                hairline(ui);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&replacement.from).monospace());
                    ui.label(muted("to"));
                    ui.label(egui::RichText::new(&replacement.to).monospace());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Remove").clicked() {
                            remove_index = Some(index);
                        }
                    });
                });
            }
            if let Some(index) = remove_index {
                let mut config = self.shared.config.lock().unwrap();
                config.replacements.remove(index);
                let snapshot = config.clone();
                drop(config);
                self.save_config_or_report(&snapshot);
            }
        });
    }

    fn settings_diagnostics(&mut self, ui: &mut egui::Ui) {
        let Some(report) = self.settings_cache.report.clone() else {
            return;
        };
        let hold_to_talk = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
        let vad = mumbl_asr::installed_vad_model().is_some();
        let model = self.shared.config.lock().unwrap().model.clone();
        let model_installed = mumbl_asr::model_path(&model).is_file();
        let microphones = self.settings_cache.sources.len();
        let status = self.shared.status.lock().unwrap().clone();

        // (ok, name, value, hint on failure)
        let capabilities: Vec<(bool, &str, String, &str)> = vec![
            (
                report.automatic_delivery.is_some(),
                "Automatic paste",
                report
                    .automatic_delivery
                    .clone()
                    .unwrap_or_else(|| "unavailable".to_owned()),
                if report.session_type == "wayland" {
                    "Install wl-copy and wtype, or use manual copy."
                } else {
                    "Install xclip and xdotool."
                },
            ),
            (
                hold_to_talk,
                "Hold-to-talk chord",
                if hold_to_talk {
                    "Super + Ctrl via XInput2".to_owned()
                } else if report.session_type == "wayland" {
                    "needs a desktop shortcut on Wayland".to_owned()
                } else {
                    "unavailable".to_owned()
                },
                "Bind `mumblctl toggle` to a shortcut in your desktop settings.",
            ),
            (
                model_installed,
                "Recognition model",
                if model_installed {
                    model.clone()
                } else {
                    format!("{model} is not installed")
                },
                "Download a model on the Model page.",
            ),
            (
                microphones > 0,
                "Microphone",
                format!(
                    "{microphones} device{} · 16 kHz mono via parec",
                    if microphones == 1 { "" } else { "s" }
                ),
                "Check that PulseAudio or PipeWire is running.",
            ),
            (
                vad,
                "Voice activity detection",
                if vad {
                    "Silero installed".to_owned()
                } else {
                    "not installed".to_owned()
                },
                "Optional. Run `mumblctl install-model silero-vad`.",
            ),
        ];

        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Capabilities").size(16.5).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if quiet_button(ui, "Copy diagnostics").clicked() {
                        let mut text = format!(
                            "Mumbl v{}\n{} ({})\nstatus: {}\n",
                            env!("CARGO_PKG_VERSION"),
                            report.desktop,
                            report.session_type,
                            status
                        );
                        for (ok, name, value, _) in &capabilities {
                            text.push_str(&format!(
                                "{} {}: {}\n",
                                if *ok { "ok  " } else { "FAIL" },
                                name,
                                value
                            ));
                        }
                        for command in &report.commands {
                            text.push_str(&format!(
                                "{} {}\n",
                                if command.available { "ok  " } else { "miss" },
                                command.name
                            ));
                        }
                        text.push_str(&format!(
                            "runtime: {}\nmodels: {}\nconfig: {}\n",
                            report.runtime_dir.display(),
                            mumbl_platform::model_dir().display(),
                            mumbl_platform::config_path().display()
                        ));
                        match mumbl_platform::copy_text(&text) {
                            Ok(()) => self.shared.set_status("Diagnostics copied."),
                            Err(error) => self.shared.set_error(format!("{error:#}")),
                        }
                    }
                    if quiet_button(ui, "Refresh").clicked() {
                        self.settings_cache.refresh();
                    }
                });
            });
            ui.add_space(6.0);
            for (index, (ok, name, value, hint)) in capabilities.iter().enumerate() {
                if index > 0 {
                    ui.add_space(6.0);
                }
                ui.horizontal(|ui| {
                    status_mark(ui, *ok);
                    ui.label(*name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(muted(value).size(13.0)).truncate());
                    });
                });
                if !ok {
                    ui.horizontal(|ui| {
                        ui.add_space(28.0);
                        ui.add(egui::Label::new(muted(*hint).size(12.5)).wrap());
                    });
                }
            }
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Session");
            let rows = [
                ("Desktop", report.desktop.clone()),
                ("Session type", report.session_type.clone()),
                (
                    "Runtime directory",
                    report.runtime_dir.display().to_string(),
                ),
                ("Models", mumbl_platform::model_dir().display().to_string()),
                (
                    "Settings file",
                    mumbl_platform::config_path().display().to_string(),
                ),
            ];
            for (index, (name, value)) in rows.iter().enumerate() {
                if index > 0 {
                    ui.add_space(4.0);
                }
                ui.horizontal(|ui| {
                    ui.label(muted(*name).size(13.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(value).monospace().size(12.5))
                                .truncate(),
                        );
                    });
                });
            }
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Helper commands");
            ui.horizontal_wrapped(|ui| {
                for command in &report.commands {
                    chip(
                        ui,
                        &command.name,
                        if command.available {
                            theme::ACCENT
                        } else {
                            theme::MUTED
                        },
                    );
                }
            });
            ui.add_space(4.0);
            ui.label(muted("Green commands were found on PATH. xclip and xdotool drive paste on X11; wl-copy and wtype on Wayland.").size(12.5));
        });
    }
}
