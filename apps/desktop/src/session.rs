//! Dictation session state shared between the UI, the control socket, and the
//! input threads: recording, chunked transcription, delivery, and config.

use anyhow::{Context, Result, bail};
use eframe::egui;
use mumbl_asr::{WorkerClient, WorkerRequest};
use mumbl_audio::{Chunk, Recorder, RecordingTooShort, SegmenterConfig};
use mumbl_core::{SessionMachine, SessionPhase, SpokenPiece, UserConfig};
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc::Receiver,
    },
    thread,
    time::{Duration, Instant},
};

/// Locks a mutex, recovering the data if another thread panicked while holding
/// it. A poisoned lock would otherwise take the whole app down on the next
/// access; every guarded value here is a plain snapshot that stays usable.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Background transcription of the chunks committed during one recording.
pub(crate) type ChunkPump = thread::JoinHandle<(Result<Vec<SpokenPiece>>, UserConfig)>;

/// A manual copy can hold the clipboard for seconds. Only check a highlight
/// for replacement after that wait, while both delivery locks are held.
pub(crate) struct DeliveryGuard<'a> {
    _clipboard: MutexGuard<'a, ()>,
    _gate: MutexGuard<'a, ()>,
    last_deselect_input: &'a AtomicU32,
}

impl DeliveryGuard<'_> {
    pub(crate) fn selection_changed(
        &self,
        original: &str,
        input_at_start: u32,
        read_selection: impl FnOnce() -> Option<String>,
    ) -> bool {
        // X11 may still return the same PRIMARY text after a click or typing.
        read_selection().as_deref() != Some(original)
            || self.last_deselect_input.load(Ordering::SeqCst) != input_at_start
    }
}

pub(crate) struct Delivered {
    window: Option<String>,
    at: Instant,
    text: String,
}

/// The previous delivery a new dictation continues, if any. Each terminal
/// dictation is a new command: a joining space there would also hide the
/// command from bash history under HISTCONTROL=ignorespace.
fn continuation(
    last: Option<&Delivered>,
    window: &Option<String>,
    terminal: bool,
) -> Option<String> {
    last.filter(|d| !terminal && d.window == *window && d.at.elapsed() < CONTINUE_WITHIN)
        .map(|d| d.text.clone())
}

/// How long a delivery stays open for continuation.
const CONTINUE_WITHIN: Duration = Duration::from_secs(5 * 60);

pub(crate) fn phase_busy(phase: SessionPhase) -> bool {
    matches!(
        phase,
        SessionPhase::Recording
            | SessionPhase::Finalizing
            | SessionPhase::Transcribing
            | SessionPhase::Transforming
    )
}

pub(crate) struct Shared {
    /// Keeps start, stop and cancel from taking each other's recorder state.
    pub(crate) session_gate: Mutex<()>,
    pub(crate) machine: Mutex<SessionMachine>,
    pub(crate) recorder: Mutex<Option<Recorder>>,
    pub(crate) pump: Mutex<Option<ChunkPump>>,
    worker: Mutex<Option<(PathBuf, WorkerClient)>>,
    worker_generation: AtomicU64,
    /// When the resident worker last loaded or transcribed.
    worker_used: Mutex<Instant>,
    /// A wired microphone to use while the system default is Bluetooth,
    /// refreshed in the background so a take never waits on `pactl`.
    bluetooth_fallback: Mutex<Option<String>>,
    /// The take that muted or lowered the speakers, and how to undo it.
    playback: crate::playback::Slot,
    /// Failed startup for the configured model, even after its error banner was dismissed.
    pub(crate) model_load_failed: AtomicBool,
    pub(crate) config_load_failed: bool,
    /// The settings file as loaded; keys this build doesn't know are written back.
    saved_config: serde_json::Map<String, serde_json::Value>,
    config_write: Mutex<()>,
    pub(crate) config_path: PathBuf,
    /// Native clipboard ownership is independent of cancellation. Delivery
    /// takes these locks in order. Cancel only waits on delivery_gate.
    clipboard: Mutex<()>,
    delivery_gate: Mutex<()>,
    pub(crate) last_snippet: Mutex<Option<(u64, PathBuf)>>,
    pub(crate) config: Mutex<UserConfig>,
    pub(crate) status: Mutex<String>,
    // Short non-sensitive feedback for Settings, separate from model readiness.
    pub(crate) notice: Mutex<Option<(&'static str, Instant)>>,
    pub(crate) error: Mutex<Option<String>>,
    pub(crate) context: Mutex<Option<egui::Context>>,
    pub(crate) focus_target: Mutex<Option<mumbl_platform::FocusTarget>>,
    /// Application focused at the most recent recording start, for Settings.
    pub(crate) last_app: Mutex<Option<String>>,
    /// The last text delivered, where, and when; a dictation into the same
    /// window soon after continues it.
    pub(crate) last_delivery: Mutex<Option<Delivered>>,
    /// Transcripts, oldest first.
    pub(crate) history: Mutex<Vec<crate::history::HistoryEntry>>,
    history_path: PathBuf,
    pub(crate) history_revision: AtomicU64,
    /// Incremented whenever History is cleared so queued async History copies
    /// cannot publish cleared entries to the clipboard.
    pub(crate) history_clear_epoch: AtomicU64,
    /// The history file may hold transcripts that memory dropped (expired or past the
    /// cap), so retention must check it even when nothing in memory expires.
    expired_on_disk: AtomicBool,
    /// The latest entry is a take from this process that was not deleted.
    /// Restored entries never count, so a fresh process has no copy-last.
    last_take_available: AtomicBool,
    pub(crate) model_installing: AtomicBool,
    pub(crate) push_to_talk_ready: AtomicBool,
    /// A dictation shortcut is held down.
    pub(crate) shortcut_held: AtomicBool,
    /// Paused from the tray: the shortcut doesn't start a take until resumed.
    /// Not saved, so a restart always listens.
    pub(crate) shortcuts_paused: AtomicBool,
    /// A recording was started by holding the dash; the X11 input thread stops
    /// it when the left button is released anywhere on screen.
    pub(crate) mouse_release_pending: AtomicBool,
    /// The shortcut Settings is recording, fed by the global listener.
    pub(crate) hotkey_capture: Mutex<Option<crate::input::HotkeyCapture>>,
    /// The global listener and the Settings window can receive the same Escape.
    pub(crate) escape_cancelled_at: Mutex<Option<Instant>>,
    /// X server time of the last click or plain keystroke, which clears or
    /// replaces a highlight; 0 when the X11 input thread is not running.
    pub(crate) last_deselect_input: AtomicU32,
    pub(crate) show_settings_requested: AtomicBool,
    /// Open Settings on the first-run setup rather than Dictation.
    pub(crate) show_setup_requested: AtomicBool,
    /// The first-run onboarding is open; its practice dictation skips local
    /// transforms.
    pub(crate) onboarding_active: AtomicBool,
    /// The transform shortcut, pressed while the onboarding is open: it
    /// polishes the onboarding's selected example instead of a real selection.
    pub(crate) onboarding_transform: AtomicBool,
    /// The selected transform is rewriting highlighted text.
    pub(crate) selection_busy: AtomicBool,
    /// The last take ended without speech-level audio, so the overlay skips
    /// the Processing pill while the worker confirms there is nothing to paste.
    pub(crate) silent_take: AtomicBool,
    /// Outcome of the latest highlighted-text transform, shown on the overlay until `until`.
    pub(crate) selection_note: Mutex<Option<SelectionNote>>,
    /// The latest committed words of a take, by take id, for the overlay's
    /// live text. Read through [`Shared::live_text`].
    live_text: Mutex<Option<(u64, String)>>,
}

/// Characters of live text the overlay shows; about two lines above the pill.
const LIVE_TEXT_CHARS: usize = 60;

/// The last `max` characters of `text` on one line, starting at a whole word
/// when the cut falls inside one.
pub(crate) fn live_tail(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let skip = line.chars().count().saturating_sub(max);
    let Some((start, _)) = line.char_indices().nth(skip).filter(|_| skip > 0) else {
        return line;
    };
    let tail = &line[start..];
    if line[..start].ends_with(' ') {
        return tail.to_owned();
    }
    tail.split_once(' ')
        .map_or(tail, |(_, rest)| rest)
        .to_owned()
}

#[derive(Debug, Clone)]
pub(crate) struct SelectionNote {
    pub(crate) text: String,
    pub(crate) failed: bool,
    pub(crate) until: Instant,
}

impl Shared {
    pub(crate) fn new() -> Self {
        Self::from_files(
            mumbl_platform::config_path(),
            mumbl_platform::history_path(),
            latest_snippet(),
        )
    }

    pub(crate) fn from_files(
        config_path: PathBuf,
        history_path: PathBuf,
        snippet: Option<PathBuf>,
    ) -> Self {
        let (loaded, failure) = match load_config(&config_path) {
            Ok(loaded) => (loaded, None),
            Err(error) => (
                LoadedConfig::default(),
                Some(format!(
                    "Could not read {}. Automatic paste is off. Fix the file and restart Mumbl to save changes. {error:#}",
                    config_path.display()
                )),
            ),
        };
        let LoadedConfig {
            mut config,
            saved,
            reset,
        } = loaded;
        let notice = (!reset.is_empty()).then(|| {
            format!(
                "Some settings in {} could not be read and were reset to their defaults: {}. The original file was kept as {}.",
                config_path.display(),
                reset.join(", "),
                config_path.with_extension("json.unreadable").display()
            )
        });
        if config.model == "parakeet" {
            config.model = mumbl_asr::PARAKEET_MODEL.into();
        }
        let mut expired_on_disk = false;
        let history = if config.keep_history {
            // Expired lines leave the file in prune_history, once this instance holds its lock.
            // Expire before the cap, so an expired row past it is still noticed.
            let mut saved = crate::history::read_all(&history_path).unwrap_or_default();
            expired_on_disk = crate::history::drop_expired(
                &mut saved,
                config.history_keep_for,
                crate::history::now_ms(),
            );
            let excess = saved.len().saturating_sub(crate::history::MAX_ENTRIES);
            saved.drain(..excess);
            expired_on_disk |= excess > 0;
            saved
        } else {
            Vec::new()
        };
        let initial_status = if mumbl_asr::model_path(&config.model).is_file() {
            "Checking the local speech model."
        } else {
            "Install a speech model before first dictation."
        };
        let mut shared = Self::from_parts(config, history_path, history, snippet, initial_status);
        shared.config_path = config_path;
        shared.config_load_failed = failure.is_some();
        shared.expired_on_disk = AtomicBool::new(expired_on_disk);
        shared.saved_config = saved;
        *lock(&shared.error) = failure.or(notice);
        shared
    }

    pub(crate) fn from_parts(
        config: UserConfig,
        history_path: PathBuf,
        history: Vec<crate::history::HistoryEntry>,
        snippet: Option<PathBuf>,
        initial_status: &str,
    ) -> Self {
        Self {
            session_gate: Mutex::new(()),
            machine: Mutex::new(SessionMachine::default()),
            recorder: Mutex::new(None),
            pump: Mutex::new(None),
            worker: Mutex::new(None),
            worker_generation: AtomicU64::new(0),
            worker_used: Mutex::new(Instant::now()),
            bluetooth_fallback: Mutex::new(None),
            playback: Default::default(),
            model_load_failed: AtomicBool::new(false),
            config_load_failed: false,
            saved_config: serde_json::Map::new(),
            config_write: Mutex::new(()),
            config_path: mumbl_platform::config_path(),
            clipboard: Mutex::new(()),
            delivery_gate: Mutex::new(()),
            last_snippet: Mutex::new(snippet.map(|path| (0, path))),
            config: Mutex::new(config),
            status: Mutex::new(initial_status.into()),
            notice: Mutex::new(None),
            error: Mutex::new(None),
            context: Mutex::new(None),
            focus_target: Mutex::new(None),
            last_app: Mutex::new(None),
            last_delivery: Mutex::new(None),
            history: Mutex::new(history),
            history_path,
            history_revision: AtomicU64::new(0),
            history_clear_epoch: AtomicU64::new(0),
            expired_on_disk: AtomicBool::new(false),
            last_take_available: AtomicBool::new(false),
            model_installing: AtomicBool::new(false),
            push_to_talk_ready: AtomicBool::new(false),
            shortcut_held: AtomicBool::new(false),
            shortcuts_paused: AtomicBool::new(false),
            mouse_release_pending: AtomicBool::new(false),
            hotkey_capture: Mutex::new(None),
            escape_cancelled_at: Mutex::new(None),
            last_deselect_input: AtomicU32::new(0),
            show_settings_requested: AtomicBool::new(false),
            show_setup_requested: AtomicBool::new(false),
            onboarding_active: AtomicBool::new(false),
            onboarding_transform: AtomicBool::new(false),
            selection_busy: AtomicBool::new(false),
            silent_take: AtomicBool::new(false),
            selection_note: Mutex::new(None),
            live_text: Mutex::new(None),
        }
    }
    pub(crate) fn set_context(&self, ctx: egui::Context) {
        *lock(&self.context) = Some(ctx);
    }
    pub(crate) fn repaint(&self) {
        if let Some(ctx) = lock(&self.context).as_ref() {
            ctx.request_repaint();
        }
    }
    pub(crate) fn set_status(&self, value: impl Into<String>) {
        *lock(&self.status) = value.into();
        self.repaint();
    }
    pub(crate) fn notify(&self, text: &'static str) {
        *lock(&self.notice) = Some((text, Instant::now()));
        self.repaint();
    }

    /// Holding the worker slot makes a start skip its background prewarm.
    #[cfg(test)]
    pub(crate) fn hold_worker(&self) -> MutexGuard<'_, Option<(PathBuf, WorkerClient)>> {
        lock(&self.worker)
    }

    pub(crate) fn set_error(&self, value: impl Into<String>) {
        *lock(&self.error) = Some(value.into());
        self.repaint();
    }

    /// Publishes take `id`'s committed words while it is still recording.
    fn publish_live_text(&self, id: u64, pieces: &[SpokenPiece]) {
        let text = live_tail(&mumbl_core::join_pieces(pieces), LIVE_TEXT_CHARS);
        // Checked and written under the machine lock, so a take that stops or
        // is replaced meanwhile never gets this take's words.
        let machine = lock(&self.machine);
        if machine.id() == id && machine.phase() == SessionPhase::Recording {
            *lock(&self.live_text) = Some((id, text));
            drop(machine);
            self.repaint();
        }
    }

    /// Live text for the take being recorded; never an older take's, and
    /// nothing once recording stops.
    pub(crate) fn live_text(&self) -> Option<String> {
        let machine = lock(&self.machine);
        if machine.phase() != SessionPhase::Recording {
            return None;
        }
        lock(&self.live_text)
            .as_ref()
            .filter(|(take, text)| *take == machine.id() && !text.is_empty())
            .map(|(_, text)| text.clone())
    }

    pub(crate) fn cue(&self, cue: crate::cues::Cue) {
        let (on, theme, volume) = {
            let config = lock(&self.config);
            (
                config.sound_effects,
                config.sound_theme,
                config.sound_effect_volume,
            )
        };
        if on {
            crate::cues::play(cue, theme, volume);
        }
    }

    pub(crate) fn start_recording(self: &Arc<Self>) -> Result<()> {
        self.start_take(false).map(|_| ())
    }

    /// `raw` skips cleanup, phrase replacements, Transforms and the signature
    /// for this take only.
    pub(crate) fn start_take(self: &Arc<Self>, raw: bool) -> Result<u64> {
        let _session = lock(&self.session_gate);
        // Without a model the whole take would be lost after release.
        let model = lock(&self.config).model.clone();
        if !mumbl_asr::model_path(&model).is_file() {
            self.cue(crate::cues::Cue::Error);
            *lock(&self.selection_note) = Some(SelectionNote {
                // The dash pill fits 26 characters.
                text: "Speech model not installed".into(),
                failed: true,
                until: Instant::now() + Duration::from_secs(5),
            });
            let message = format!(
                "{model} is not installed. Download it in Settings → Dictation → Speech model."
            );
            // Also for mumblctl starts, whose own error only reaches a terminal.
            self.set_error(message.clone());
            bail!(message)
        }
        let focus = mumbl_platform::focused_window();
        // A rejected start must not change the target of an in-flight result.
        let started = lock(&self.machine).start();
        let id = started.inspect_err(|_| self.cue(crate::cues::Cue::Error))?;
        if let Some(app) = focus.as_ref().and_then(|f| f.app_name.clone()) {
            *lock(&self.last_app) = Some(app);
        }
        *lock(&self.focus_target) = focus;
        *lock(&self.live_text) = None;
        // An earlier take's note must not come back when this one ends. Expire
        // it: mumblctl may still be about to read a transform's outcome.
        if let Some(note) = lock(&self.selection_note).as_mut() {
            note.until = Instant::now();
        }
        // Reload a model unloaded while idle during the recording, not after it.
        if self.worker.try_lock().is_ok_and(|slot| slot.is_none()) {
            self.prewarm_worker(false);
        }
        let mut config = lock(&self.config).clone();
        if raw {
            config = config.raw();
        }
        let playback = crate::playback::Quieting::from_config(&config);
        match Recorder::start_with(
            self.capture_source(&config).as_deref(),
            SegmenterConfig::streaming(config.streaming),
        ) {
            Ok(mut recorder) => {
                let chunks = recorder
                    .take_chunks()
                    .context("recorder did not provide a chunk stream")?;
                let buffer = recorder.buffer().context("recording buffer is missing")?;
                if !self.onboarding_active.load(Ordering::SeqCst) {
                    crate::transforms::preload(&config.transforms);
                }
                let shared = self.clone();
                let pump = thread::Builder::new()
                    .name("mumbl-chunk-pump".into())
                    .spawn(move || {
                        // Keep the fd alive until the pump finishes, including if a
                        // cancelled session is still waiting for a worker response.
                        let pieces = shared.pump_chunks(id, chunks, buffer.path(), &config);
                        (pieces, config)
                    })
                    .context("start chunk transcription")?;
                *lock(&self.pump) = Some(pump);
                *lock(&self.recorder) = Some(recorder);
                let kind = if raw { "Recording raw" } else { "Recording" };
                self.set_status(format!("{kind} (session {id})…"));
                self.cue(crate::cues::Cue::Start);
                self.quiet_playback(id, playback);
                Ok(id)
            }
            Err(error) => {
                *lock(&self.focus_target) = None;
                let _ = lock(&self.machine).fail(id);
                self.cue(crate::cues::Cue::Error);
                Err(error)
            }
        }
    }

    /// Mutes or lowers the speakers once take `id` has recorded for
    /// [`crate::playback::QUIET_AFTER`].
    fn quiet_playback(self: &Arc<Self>, id: u64, how: crate::playback::Quieting) {
        if how.mode == mumbl_core::RecordingPlayback::Unchanged {
            return;
        }
        let shared = self.clone();
        let _ = thread::Builder::new()
            .name("mumbl-quiet-playback".into())
            .spawn(move || {
                thread::sleep(crate::playback::QUIET_AFTER);
                // Check and quiet the same output, even if the default changes meanwhile.
                let sink = mumbl_platform::default_sink_name();
                if how.speakers_only
                    && sink
                        .as_deref()
                        .is_some_and(mumbl_platform::sink_uses_headphones)
                {
                    return;
                }
                // Held while changing the volume: a restore after the take
                // ends waits for this, and then undoes it.
                let mut slot = lock(&shared.playback);
                // Re-checked during quieting: pausing players can take seconds.
                let recording = || {
                    let machine = lock(&shared.machine);
                    machine.id() == id && machine.phase() == SessionPhase::Recording
                };
                if slot.is_none() {
                    *slot = crate::playback::quiet(how, sink, recording).map(|q| (id, q));
                }
            });
    }

    /// Puts back the speakers take `id` (or with `None`, any take) muted or
    /// lowered. Call after the take has left Recording.
    pub(crate) fn restore_playback(&self, id: Option<u64>) {
        crate::playback::restore_slot(&self.playback, id);
    }

    /// Window title and highlighted text, bounded so they cannot crowd out
    /// vocabulary in the prompt.
    fn screen_context(&self) -> Option<String> {
        let window = lock(&self.focus_target)
            .as_ref()
            .map(|t| t.window_id.clone());
        let title = window
            .as_deref()
            .and_then(mumbl_platform::window_title)
            .map(|t| t.chars().take(120).collect::<String>());
        let selection = mumbl_platform::primary_selection()
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .map(|s| s.chars().take(400).collect::<String>());
        let parts: Vec<String> = title.into_iter().chain(selection).collect();
        (!parts.is_empty()).then(|| parts.join(". "))
    }

    /// Transcribe each chunk in order, through the tail after stop or cancel.
    pub(crate) fn pump_chunks(
        self: &Arc<Self>,
        id: u64,
        chunks: Receiver<Chunk>,
        audio_path: &Path,
        config: &UserConfig,
    ) -> Result<Vec<SpokenPiece>> {
        let model = mumbl_asr::model_path(&config.model);
        if !model.is_file() {
            bail!("model '{}' is not installed", config.model)
        }
        let language = if mumbl_asr::english_only(&config.model) {
            Some("en".to_owned())
        } else {
            config.language.clone()
        };
        // Parakeet accepts a vocabulary but has no text prompt. Avoid reading a
        // window title or selection when the active model cannot use it.
        let use_prompt = !mumbl_asr::is_parakeet(&config.model);
        let screen_context = (use_prompt && config.screen_context)
            .then(|| self.screen_context())
            .flatten();
        let mut pieces: Vec<SpokenPiece> = Vec::new();
        for chunk in chunks {
            if lock(&self.machine).id() != id {
                bail!("session was cancelled")
            }
            let request = WorkerRequest {
                id,
                audio_path: audio_path.to_owned(),
                language: language.clone(),
                chunk: Some(chunk.index),
                byte_offset: Some(chunk.byte_offset),
                byte_length: Some(chunk.byte_length),
                initial_prompt: use_prompt
                    .then(|| mumbl_core::join_pieces(&pieces))
                    .filter(|text| !text.is_empty()),
                clean_style_bias: false,
                vocabulary: config.vocabulary.clone(),
                screen_context: screen_context.clone(),
            };
            let text = self.transcribe_with_worker(&model, &request)?;
            pieces.push(SpokenPiece {
                start_ms: chunk.speech_start_ms,
                end_ms: chunk.speech_end_ms,
                text,
            });
            if config.live_text && config.streaming {
                self.publish_live_text(id, &pieces);
            }
        }
        Ok(pieces)
    }

    /// Sends one request to the resident worker, restarting it once on failure.
    pub(crate) fn transcribe_with_worker(
        &self,
        model: &Path,
        request: &WorkerRequest,
    ) -> Result<String> {
        let mut worker_guard = lock(&self.worker);
        let is_current = || lock(&self.machine).id() == request.id;
        if !is_current() {
            bail!("session was cancelled");
        }
        let start_worker = |retry| {
            let device = lock(&self.config).compute_device;
            let result = if retry {
                WorkerClient::spawn_for_retry(model, device)
            } else {
                WorkerClient::spawn_preferred(model, device)
            };
            self.model_load_failed
                .store(result.is_err(), Ordering::SeqCst);
            result
        };
        if worker_guard.as_ref().is_some_and(|(path, _)| path != model) {
            *worker_guard = None;
        }
        let (_, worker) = match worker_guard.as_mut() {
            Some(worker) => worker,
            None => worker_guard.insert((model.to_owned(), start_worker(false)?)),
        };
        let result = match worker.transcribe_checked(request, is_current) {
            Ok(text) => Ok(text),
            Err(first) => {
                *worker_guard = None;
                if !is_current() {
                    return Err(first);
                }
                let mut replacement = start_worker(true)?;
                let retry = replacement
                    .transcribe_checked(request, is_current)
                    .with_context(|| format!("inference retry after: {first:#}"))?;
                *worker_guard = Some((model.to_owned(), replacement));
                Ok(retry)
            }
        };
        // The idle time starts when a long transcription ends, not when it began.
        *lock(&self.worker_used) = Instant::now();
        result
    }

    pub(crate) fn stop_recording(self: &Arc<Self>) -> Result<()> {
        let _session = lock(&self.session_gate);
        self.stop_recording_inner()
    }

    pub(crate) fn stop_recording_if_id(self: &Arc<Self>, expected_id: u64) -> Result<()> {
        let _session = lock(&self.session_gate);
        let machine = lock(&self.machine);
        if machine.id() != expected_id || machine.phase() != SessionPhase::Recording {
            return Ok(());
        }
        drop(machine);
        self.stop_recording_inner()
    }

    fn stop_recording_inner(self: &Arc<Self>) -> Result<()> {
        let recorder = lock(&self.recorder)
            .take()
            .context("there is no active recording")?;
        self.mouse_release_pending.store(false, Ordering::SeqCst);
        self.silent_take
            .store(!recorder.heard_speech(), Ordering::SeqCst);
        let pump = lock(&self.pump).take();
        let id = lock(&self.machine).id();
        lock(&self.machine).transition(id, SessionPhase::Finalizing)?;
        // After leaving Recording, so a late phrase cannot publish again.
        *lock(&self.live_text) = None;
        self.set_status("Finalizing audio…");
        let shared = self.clone();
        thread::spawn(move || {
            // No duration check here: the overlay's auto-stop fires at the cap, so
            // the stopped length is always slightly over it (issue #7).
            let recording = recorder.stop();
            // After capture ends, so the tone is not in the take.
            // Speakers first, so a muted output plays the tone, but without
            // holding up the transcript.
            let cue = shared.clone();
            thread::spawn(move || {
                cue.restore_playback(Some(id));
                cue.cue(crate::cues::Cue::Stop);
            });
            let result = shared.finish_recording(id, recording, pump);
            if let Err(error) = result {
                let current = lock(&shared.machine).id();
                if current != id {
                    return;
                }
                if is_soft_failure(&error) {
                    // A brief tap or silence is not a failure worth an error banner:
                    // drop straight back to idle.
                    *lock(&shared.focus_target) = None;
                    let _ = lock(&shared.machine).discard(id);
                    shared.set_status("Nothing to transcribe; no text was inserted.");
                } else {
                    // A cancel that won the race already played its own cue.
                    if lock(&shared.machine).fail(id).is_ok() {
                        shared.cue(crate::cues::Cue::Error);
                    }
                    shared.set_error(format!("{error:#}"));
                    shared.set_status("Dictation failed; no text was inserted.");
                }
            }
        });
        Ok(())
    }

    fn finish_recording(
        self: &Arc<Self>,
        id: u64,
        recording: Result<mumbl_audio::Recording>,
        pump: Option<ChunkPump>,
    ) -> Result<()> {
        let recording = recording?;
        lock(&self.machine).transition(id, SessionPhase::Transcribing)?;
        self.set_status("Transcribing locally…");
        // The pump has been transcribing committed phrases during the
        // recording; only the tail chunk is usually still outstanding.
        let (pieces, config) = pump
            .context("chunk transcription was not running")?
            .join()
            .map_err(|_| anyhow::anyhow!("chunk transcription thread panicked"))?;
        // Export outside the session lock so cancellation can advance
        // the ID promptly. A cancelled export is removed before it is
        // exposed as the latest snippet.
        if config.save_audio_snippets {
            match save_snippet(&recording, id) {
                Ok(path) => {
                    let machine = lock(&self.machine);
                    if machine.id() != id {
                        drop(machine);
                        let _ = fs::remove_file(&path);
                        bail!("session was cancelled")
                    }
                    *lock(&self.last_snippet) = Some((id, path));
                }
                Err(error) => self.set_error(format!(
                    "Could not save audio snippet: {error:#}. Transcription will continue."
                )),
            }
        }
        if lock(&self.machine).id() != id {
            bail!("session was cancelled")
        }
        let pieces = pieces?;
        // Keep the capture file alive until every chunk has been read.
        drop(recording);
        let raw = mumbl_core::join_pieces(&pieces);
        if raw.trim().is_empty() {
            return Err(NoSpeechDetected.into());
        }
        let (app, window, terminal, any_terminal) =
            lock(&self.focus_target)
                .as_ref()
                .map_or((None, None, false, false), |t| {
                    (
                        t.app_name.clone(),
                        Some(t.window_id.clone()),
                        mumbl_platform::is_terminal(Some(t)),
                        mumbl_platform::is_any_terminal(Some(t)),
                    )
                });
        let style = mumbl_core::style_for(&config.app_profiles, app.as_deref());
        let mut cleanup_options = style.options(&config.text_cleanup);
        cleanup_options.vocabulary = config.vocabulary.clone();
        cleanup_options.sounds_like = config.sounds_like_replacements();
        // Require clipboard-splice permission at recording start, before the
        // read, AND after the read completes so revocation mid-read takes effect.
        let mut splice_allowed = cleanup_options.english
            && cleanup_options.spoken_commands
            && cleanup_options.spoken_clipboard_splice
            && lock(&self.config).text_cleanup.spoken_clipboard_splice;
        let mut clipboard_splice = (splice_allowed
            && mumbl_core::has_clipboard_splice_trigger(&raw))
        .then(mumbl_platform::clipboard_text)
        .flatten();
        if splice_allowed && !lock(&self.config).text_cleanup.spoken_clipboard_splice {
            splice_allowed = false;
            clipboard_splice = None;
        }
        cleanup_options.spoken_clipboard_splice = splice_allowed;
        let previous = continuation(lock(&self.last_delivery).as_ref(), &window, terminal);
        let mut transcript = lock(&self.machine).finish_after_with_clipboard(
            id,
            raw,
            &config.replacements,
            &cleanup_options,
            previous.as_deref(),
            clipboard_splice.as_deref(),
        )?;
        transcript.raw_take = config.raw_take;
        transcript.cleaned = if config.raw_take {
            // The words as heard: no spacing rules, and no join to the last take.
            transcript.raw.trim().to_owned()
        } else {
            style.finish(transcript.cleaned)
        };
        if transcript.cleaned.is_empty() {
            return Err(NoSpeechDetected.into());
        }
        let mut voice_prompt = None;
        let mut failed = None;
        let transforms =
            config.transforms.enabled && !self.onboarding_active.load(Ordering::SeqCst);
        if transforms && config.transforms.voice_prompt {
            match mumbl_core::extract_voice_prompt(&transcript.cleaned) {
                mumbl_core::VoicePromptMatch::Prompt(vp) => voice_prompt = Some(vp),
                mumbl_core::VoicePromptMatch::Escaped(unescaped) => {
                    transcript.cleaned = crate::transforms::preserve_delivery_boundaries(
                        &transcript.cleaned,
                        &unescaped,
                    );
                }
                mumbl_core::VoicePromptMatch::None => {}
            }
        }
        if let Some(vp) = voice_prompt.filter(|vp| crate::transforms::fits_auto_apply(&vp.body)) {
            lock(&self.machine).transition(id, SessionPhase::Transforming)?;
            self.set_status("Applying voice prompt locally…");
            match crate::transforms::transform_with_instruction(
                &config.transforms,
                &vp.instruction,
                &vp.body,
                || lock(&self.machine).id() == id,
            ) {
                Ok(text) => {
                    let text =
                        crate::transforms::preserve_delivery_boundaries(&transcript.cleaned, &text);
                    lock(&self.machine).finish_transform(id)?;
                    transcript.cleaned = text;
                }
                Err(error) => failed = Some(error),
            }
        } else if transforms
            && config.transforms.auto_apply
            && !transcript.cleaned.trim().is_empty()
            && crate::transforms::fits_auto_apply(&transcript.cleaned)
        {
            lock(&self.machine).transition(id, SessionPhase::Transforming)?;
            self.set_status(format!(
                "Applying {} locally…",
                config.transforms.mode.label()
            ));
            match crate::transforms::transform(&config.transforms, &transcript.cleaned, || {
                lock(&self.machine).id() == id
            }) {
                Ok(text) => {
                    let text =
                        crate::transforms::preserve_delivery_boundaries(&transcript.cleaned, &text);
                    lock(&self.machine).finish_transform(id)?;
                    transcript.cleaned = text;
                }
                Err(error) => failed = Some(error),
            }
        }
        // Cancelling stops a transform too; a cancelled take is not remembered.
        if failed.is_some() && lock(&self.machine).id() != id {
            bail!("session was cancelled");
        }
        transcript.cleaned = mumbl_core::apply_dictation_signature(
            &transcript.cleaned,
            &config.dictation_signature,
            any_terminal || style == mumbl_core::AppStyle::Raw,
        );
        self.remember(
            &transcript,
            app,
            Some(config.model.clone()),
            config.keep_history,
        );
        self.set_status("Transcript ready");
        let _delivery = self.begin_delivery();
        let is_current = || lock(&self.machine).id() == id;
        if !is_current() {
            bail!("session was cancelled");
        }
        if let Some(error) = failed {
            // As for a paste: a trailing line break would run the line in a shell.
            let text = if terminal {
                transcript.cleaned.trim_end_matches(['\n', '\r'])
            } else {
                &transcript.cleaned
            };
            return self.copy_untransformed(id, text, error);
        }
        if self.can_paste() {
            let target = lock(&self.focus_target).take();
            // The live setting: it may change while a take records.
            let restore = !lock(&self.config).keep_on_clipboard;
            match mumbl_platform::deliver_text_to_checked(
                &transcript.cleaned,
                target.as_ref(),
                is_current,
                restore,
            )? {
                mumbl_platform::DeliveryOutcome::Attempted => {
                    *lock(&self.last_delivery) = Some(Delivered {
                        window: window.clone(),
                        at: Instant::now(),
                        text: transcript.cleaned.clone(),
                    });
                    let mut machine = lock(&self.machine);
                    machine.transition(id, SessionPhase::DeliveryAttempted)?;
                    machine.transition(id, SessionPhase::Idle)?;
                    drop(machine);
                    self.set_status(
                        match target.as_ref().and_then(|t| t.app_name.as_deref()) {
                            Some(app) => format!("Paste attempted in {app}. Check the field; your transcript is available in Settings."),
                            None => "Paste attempted. Check the field; your transcript is available in Settings.".to_owned(),
                        },
                    );
                    self.notify("Paste attempted. Check the destination or copy from History.");
                    self.mark_dictated();
                }
                mumbl_platform::DeliveryOutcome::ManualRequired => {
                    lock(&self.machine).transition(id, SessionPhase::Idle)?;
                    self.set_status(
                        "Automatic paste is unavailable here. The transcript is on the clipboard.",
                    );
                    self.notify("Paste unavailable. Your transcript is on the clipboard.");
                    self.mark_dictated();
                }
                mumbl_platform::DeliveryOutcome::ClipboardChanged => {
                    lock(&self.machine).transition(id, SessionPhase::Idle)?;
                    self.set_status(
                        "Paste skipped: the clipboard changed or could not be checked. Copy the transcript from History.",
                    );
                    self.notify(
                        "Paste skipped: the clipboard changed. Copy your transcript from History.",
                    );
                    self.mark_dictated();
                }
                mumbl_platform::DeliveryOutcome::Cancelled => {}
            }
        } else {
            *lock(&self.focus_target) = None;
            mumbl_platform::copy_text(&transcript.cleaned)?;
            // A completed copy is terminal. Quitting cancels only unfinished takes.
            lock(&self.machine).transition(id, SessionPhase::Idle)?;
            self.set_status("Copied to the clipboard.");
            self.notify("Transcript copied to the clipboard.");
            self.mark_dictated();
        }
        Ok(())
    }

    /// A failed rewrite must not cost the user their words. They asked for the
    /// rewritten text, so the original is copied, never pasted. The caller
    /// holds the delivery guard.
    fn copy_untransformed(&self, id: u64, text: &str, error: anyhow::Error) -> Result<()> {
        if let Err(copy) = mumbl_platform::copy_text(text) {
            return Err(error.context(format!(
                "Transform failed, and the original could not be copied ({copy:#}). Copy it from History"
            )));
        }
        {
            let mut machine = lock(&self.machine);
            machine.finish_transform(id)?;
            // Before Idle, which lets a new take start and expire this note.
            *lock(&self.selection_note) = Some(SelectionNote {
                // The dash pill fits 26 characters.
                text: "Transform failed; copied.".into(),
                failed: true,
                until: Instant::now() + Duration::from_secs(5),
            });
            machine.transition(id, SessionPhase::Idle)?;
        }
        self.cue(crate::cues::Cue::Error);
        let message =
            format!("Transform failed; the original was copied to the clipboard. {error:#}");
        self.set_error(message.clone());
        self.set_status(message);
        Ok(())
    }

    /// Records the first successful dictation so Settings can stop leading
    /// with the tutorial.
    pub(crate) fn mark_dictated(&self) {
        if !lock(&self.config).has_dictated {
            let _ = self.update_config(|c| c.has_dictated = true);
        }
    }

    pub(crate) fn cancel(&self) {
        let _session = lock(&self.session_gate);
        self.mouse_release_pending.store(false, Ordering::SeqCst);
        let cancelled_id = {
            let mut machine = lock(&self.machine);
            let active = matches!(
                machine.phase(),
                SessionPhase::Recording
                    | SessionPhase::Finalizing
                    | SessionPhase::Transcribing
                    | SessionPhase::Transforming
                    | SessionPhase::Ready
            );
            let id = machine.id();
            machine.cancel();
            active.then_some(id)
        };
        if let Some(id) = cancelled_id {
            // Off this thread, which may be the UI's: undo a muted or lowered
            // output with pactl, then play the tone through it.
            let (slot, on, theme, volume) = {
                let config = lock(&self.config);
                let c = &*config;
                (
                    self.playback.clone(),
                    c.sound_effects,
                    c.sound_theme,
                    c.sound_effect_volume,
                )
            };
            thread::spawn(move || {
                crate::playback::restore_slot(&slot, Some(id));
                if on {
                    crate::cues::play(crate::cues::Cue::Cancel, theme, volume);
                }
            });
            let mut snippet = lock(&self.last_snippet);
            if snippet
                .as_ref()
                .is_some_and(|(snippet_id, _)| *snippet_id == id)
                && let Some((_, path)) = snippet.take()
            {
                let _ = fs::remove_file(path);
            }
        }
        if let Some(recorder) = lock(&self.recorder).take() {
            recorder.cancel();
        }
        // The segmenter closes its channel on cancel, so the pump winds down on
        // its own; its result is discarded.
        drop(lock(&self.pump).take());
        *lock(&self.live_text) = None;
        // An already committed paste can finish, but none may start after
        // cancellation has returned to its caller.
        let _delivery = lock(&self.delivery_gate);
        *lock(&self.focus_target) = None;
        self.set_status("Cancelled. Late results will be ignored.");
        self.notify("Dictation cancelled.");
    }

    /// Add a transcript to memory and persist it only if history was enabled
    /// at both recording start and completion. Holding the history lock while
    /// checking the current setting serializes writes with Clear transcripts.
    pub(crate) fn remember(
        &self,
        transcript: &mumbl_core::Transcript,
        app: Option<String>,
        model: Option<String>,
        keep_at_start: bool,
    ) {
        let mut history = lock(&self.history);
        let keep_on_disk = keep_at_start && lock(&self.config).keep_history;
        let now = crate::history::now_ms();
        if let Err(error) = self.drop_expired_history(&mut history, now) {
            self.set_error(format!("remove old transcripts: {error:#}"));
        }
        let entry = crate::history::HistoryEntry {
            at: now,
            // Copy-last and History must reproduce the delivered text, even
            // when the entire dictation was a spoken line break.
            text: transcript.cleaned.clone(),
            raw: transcript.raw.trim().to_owned(),
            app,
            model,
            raw_take: transcript.raw_take,
            memory_only: !keep_on_disk,
        };
        history.push(entry.clone());
        self.history_revision.fetch_add(1, Ordering::SeqCst);
        self.last_take_available.store(true, Ordering::SeqCst);
        let trimmed = history.len() > crate::history::MAX_ENTRIES;
        if trimmed {
            let excess = history.len() - crate::history::MAX_ENTRIES;
            history.drain(..excess);
            // The file still holds them until the rewrite below succeeds.
            self.expired_on_disk.store(true, Ordering::SeqCst);
        }
        if keep_on_disk {
            let saved = if trimmed {
                crate::history::rewrite_to(&self.history_path, &history)
            } else {
                crate::history::append_to(&self.history_path, &entry)
            };
            if let Err(error) = saved {
                self.set_error(format!("save transcripts: {error:#}"));
            } else if trimmed {
                self.expired_on_disk.store(false, Ordering::SeqCst);
            }
        }
    }

    /// Drop transcripts older than the chosen retention, from disk, then memory.
    pub(crate) fn prune_history(&self) -> Result<()> {
        let mut history = lock(&self.history);
        self.drop_expired_history(&mut history, crate::history::now_ms())
    }

    fn drop_expired_history(
        &self,
        history: &mut Vec<crate::history::HistoryEntry>,
        now: i64,
    ) -> Result<()> {
        let (keep, keep_for) = {
            let config = lock(&self.config);
            (config.keep_history, config.history_keep_for)
        };
        if !keep || keep_for.max_age_ms().is_none() {
            return Ok(());
        }
        let latest = history.last().cloned();
        let dropped = crate::history::drop_expired(history, keep_for, now);
        if dropped {
            if history.last() != latest.as_ref() {
                // copy-last and paste-last must not fall back to an older entry.
                self.last_take_available.store(false, Ordering::SeqCst);
                *lock(&self.last_delivery) = None;
            }
            self.history_clear_epoch.fetch_add(1, Ordering::SeqCst);
            self.history_revision.fetch_add(1, Ordering::SeqCst);
        }
        if dropped || self.expired_on_disk.swap(false, Ordering::SeqCst) {
            // Filter the whole file, like delete_history_entry: memory may hold less.
            let pruned = crate::history::read_all(&self.history_path).and_then(|mut saved| {
                let before = saved.len();
                crate::history::drop_expired(&mut saved, keep_for, now);
                let excess = saved.len().saturating_sub(crate::history::MAX_ENTRIES);
                saved.drain(..excess);
                if saved.len() != before {
                    crate::history::rewrite_to(&self.history_path, &saved)?;
                }
                Ok(())
            });
            if pruned.is_err() {
                // Retried on the next background tick; Clear all stays available.
                self.expired_on_disk.store(true, Ordering::SeqCst);
            }
            pruned?;
        }
        Ok(())
    }

    /// Transcripts missing from memory may still be on disk.
    pub(crate) fn expired_on_disk(&self) -> bool {
        self.expired_on_disk.load(Ordering::SeqCst)
    }

    /// Remove one entry from disk, then memory. Equal entries are interchangeable.
    pub(crate) fn delete_history_entry(&self, entry: &crate::history::HistoryEntry) -> Result<()> {
        let mut history = lock(&self.history);
        let index = history
            .iter()
            .rposition(|e| e == entry)
            .context("That transcript is no longer in History.")?;
        if !entry.memory_only {
            // Filter the file itself, not memory, which may hold less than the file if
            // loading failed. Write first so a failure changes nothing and can be retried.
            let mut saved = crate::history::read_from(&self.history_path)?;
            if let Some(position) = saved.iter().rposition(|e| e == entry) {
                saved.remove(position);
                crate::history::rewrite_to(&self.history_path, &saved)?;
            }
        }
        history.remove(index);
        if index == history.len() {
            // copy-last and paste-last must not fall back to an older entry.
            self.last_take_available.store(false, Ordering::SeqCst);
            *lock(&self.last_delivery) = None;
        }
        // Queued copies of the deleted text are dropped like after Clear all.
        self.history_clear_epoch.fetch_add(1, Ordering::SeqCst);
        self.history_revision.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    pub(crate) fn has_unretained_history(&self) -> bool {
        !lock(&self.config).keep_history && crate::history::saved_copies_exist(&self.history_path)
    }

    /// Recheck the confirmation target while holding the same lock as remember.
    pub(crate) fn clear_history(&self, expected: Option<u64>) -> Result<()> {
        let mut history = lock(&self.history);
        if expected.is_some_and(|revision| revision != self.history_revision.load(Ordering::SeqCst))
        {
            bail!("History changed. Review the new entries before clearing.")
        }
        // Forget the in-memory copy even if deletion fails; Settings offers a retry.
        let deleted = crate::history::delete_at(&self.history_path);
        self.expired_on_disk
            .store(deleted.is_err(), Ordering::SeqCst);
        history.clear();
        *lock(&self.last_delivery) = None;
        self.history_clear_epoch.fetch_add(1, Ordering::SeqCst);
        self.history_revision.fetch_add(1, Ordering::SeqCst);
        deleted
    }

    /// An unreadable profile starts in recovery mode. Never send keystrokes
    /// with fallback settings, even if the desktop supports pasting.
    pub(crate) fn automatic_paste_allowed(&self) -> bool {
        !self.config_load_failed
    }

    /// Ask after [`Self::begin_delivery`]. Pasting around a shortcut that is
    /// still held would press it again and start a take.
    pub(crate) fn can_paste(&self) -> bool {
        self.automatic_paste_allowed() && !self.shortcut_held.load(Ordering::SeqCst)
    }

    pub(crate) fn begin_delivery(&self) -> DeliveryGuard<'_> {
        // Pasting lifts held modifiers and presses them again, which would
        // start a new take with the shortcut that just ended this one.
        let limit = Instant::now() + Duration::from_secs(2);
        while self.shortcut_held.load(Ordering::SeqCst) && Instant::now() < limit {
            thread::sleep(Duration::from_millis(20));
        }
        DeliveryGuard {
            _clipboard: lock(&self.clipboard),
            _gate: lock(&self.delivery_gate),
            last_deselect_input: &self.last_deselect_input,
        }
    }

    // Hold the reservation until the backend flushes native clipboard output.
    // Reject a competing Cut before text is removed from its editor.
    pub(crate) fn reserve_clipboard(&self, ui: &egui::Ui) -> Option<MutexGuard<'_, ()>> {
        let copy_event = |e: &egui::Event| matches!(e, egui::Event::Copy | egui::Event::Cut);
        if !ui.input(|i| i.events.iter().any(copy_event)) {
            return None;
        }
        if let Ok(guard) = self.clipboard.try_lock() {
            return Some(guard);
        }
        ui.input_mut(|i| i.events.retain(|e| !copy_event(e)));
        self.set_error("Mumbl is delivering text. Copy or cut again when it finishes.");
        None
    }

    /// A competing clipboard write between automatic copy and paste could
    /// insert private text into the wrong window. Never queue it for later.
    pub(crate) fn copy_manually(&self, text: &str) -> Result<()> {
        let _clipboard = self.clipboard.try_lock().map_err(|_| {
            anyhow::anyhow!("Mumbl is delivering text. Copy again when it finishes.")
        })?;
        mumbl_platform::copy_text(text)
    }

    // Match the History and Scratchpad actions. An in-flight transform is
    // eligible only once remember publishes it, even if History was cleared.
    pub(crate) fn last_text(&self) -> Result<String> {
        let history = lock(&self.history);
        // Preserve the CLI contract: a fresh process has no last dictation,
        // even if it restored older entries for the History page.
        if !self.last_take_available.load(Ordering::SeqCst) {
            bail!("there is no transcript yet");
        }
        history
            .last()
            .map(|entry| entry.text.clone())
            .context("there is no transcript yet")
    }

    pub(crate) fn copy_last(&self) -> Result<()> {
        let text = self.last_text()?;
        self.copy_manually(&text)?;
        self.set_status("Last transcript copied.");
        Ok(())
    }

    /// Recover a missed paste: deliver the last transcript into whichever
    /// window has focus now, with the same terminal and clipboard checks.
    pub(crate) fn paste_last(&self) -> Result<()> {
        // Ready is a take still being delivered; pasting it too would double it.
        let (session, revision) = {
            let machine = lock(&self.machine);
            if phase_busy(machine.phase()) || machine.phase() == SessionPhase::Ready {
                bail!("Finish dictating first.");
            }
            (machine.id(), self.history_revision.load(Ordering::SeqCst))
        };
        let text = self.last_text()?;
        // The window focused when asked, not one switched to during the wait.
        let target = mumbl_platform::focused_window();
        // shortcut: a fixed wait for the Ctrl+Alt+V chord to be released, so the
        // paste key is not swallowed or modifiers left held; poll the keymap if it misses.
        thread::sleep(Duration::from_millis(400));
        // A new take or Clear History meanwhile cancels this paste.
        let idle = || {
            lock(&self.machine).id() == session
                && self.history_revision.load(Ordering::SeqCst) == revision
        };
        let _delivery = self.begin_delivery();
        if !idle() {
            bail!("Dictation started or History was cleared.");
        }
        let outcome = if self.can_paste() {
            let restore = !lock(&self.config).keep_on_clipboard;
            mumbl_platform::deliver_text_to_checked(&text, target.as_ref(), idle, restore)?
        } else {
            mumbl_platform::copy_text(&text)?;
            mumbl_platform::DeliveryOutcome::ManualRequired
        };
        self.set_status(match outcome {
            mumbl_platform::DeliveryOutcome::Attempted => {
                *lock(&self.last_delivery) = Some(Delivered {
                    window: target.map(|t| t.window_id),
                    at: Instant::now(),
                    text,
                });
                "Paste attempted. Check the field."
            }
            mumbl_platform::DeliveryOutcome::ManualRequired => {
                "Automatic paste is unavailable here. The last transcript is on the clipboard."
            }
            mumbl_platform::DeliveryOutcome::ClipboardChanged => {
                bail!("Paste skipped: the clipboard changed. Try again.")
            }
            mumbl_platform::DeliveryOutcome::Cancelled => {
                bail!("Dictation started or History was cleared.")
            }
        });
        Ok(())
    }

    pub(crate) fn toggle(self: &Arc<Self>, raw: bool) -> Result<()> {
        let phase = lock(&self.machine).phase();
        if phase == SessionPhase::Recording {
            self.stop_recording()
        } else {
            self.start_take(raw).map(|_| ())
        }
    }

    // Writers share the same temporary file. Apply each change to the latest
    // configuration and publish only successfully persisted selections.
    pub(crate) fn update_config(&self, edit: impl FnOnce(&mut UserConfig)) -> Result<()> {
        if self.config_load_failed {
            bail!(
                "Fix {} and restart Mumbl before changing settings.",
                self.config_path.display()
            );
        }
        let _write = lock(&self.config_write);
        let mut next = lock(&self.config).clone();
        edit(&mut next);
        // Revocation must also take effect when the settings file is read-only.
        // Never publish an opt-in until the save has succeeded.
        let revoked = {
            let mut current = lock(&self.config);
            let revoked = (current.keep_history && !next.keep_history)
                || (current.screen_context && !next.screen_context)
                || (current.save_audio_snippets && !next.save_audio_snippets)
                || (current.text_cleanup.spoken_clipboard_splice
                    && !next.text_cleanup.spoken_clipboard_splice);
            current.keep_history &= next.keep_history;
            current.screen_context &= next.screen_context;
            current.save_audio_snippets &= next.save_audio_snippets;
            current.text_cleanup.spoken_clipboard_splice &=
                next.text_cleanup.spoken_clipboard_splice;
            revoked
        };
        if let Err(error) = save_config(&self.config_path, &next, &self.saved_config) {
            if revoked {
                return Err(error.context(
                    "Disabled for this session. Check this preference after restarting.",
                ));
            }
            return Err(error);
        }
        *lock(&self.config) = next;
        Ok(())
    }

    /// The pinned microphone, or a wired one in place of a Bluetooth default.
    pub(crate) fn capture_source(&self, config: &UserConfig) -> Option<String> {
        config.microphone.clone().or_else(|| {
            config
                .avoid_bluetooth_microphone
                .then(|| lock(&self.bluetooth_fallback).clone())
                .flatten()
        })
    }

    /// [`Self::capture_source`] for the saved settings, for display.
    pub(crate) fn recording_source(&self) -> Option<String> {
        self.capture_source(&lock(&self.config))
    }

    /// Kept current even with the setting off, so turning it on applies at once.
    pub(crate) fn refresh_bluetooth_fallback(&self) {
        let fallback = mumbl_platform::non_bluetooth_default_source();
        *lock(&self.bluetooth_fallback) = fallback;
    }

    /// `announce: false` loads for a take in progress, which owns the status
    /// line; load errors still show.
    pub(crate) fn prewarm_worker(self: &Arc<Self>, announce: bool) {
        let shared = self.clone();
        let generation = self.worker_generation.load(Ordering::SeqCst);
        let (selected, device) = {
            let config = lock(&self.config);
            (config.model.clone(), config.compute_device)
        };
        thread::spawn(move || {
            let model = mumbl_asr::model_path(&selected);
            if !model.is_file() {
                return;
            }
            // Reserve the worker slot before startup. A first recording waits
            // for this worker instead of loading a second copy of the model.
            // Neither recording cancellation nor Settings holds this lock.
            let mut slot = lock(&shared.worker);
            if shared.worker_generation.load(Ordering::SeqCst) != generation || slot.is_some() {
                return;
            }
            let result = WorkerClient::spawn_preferred(&model, device);
            shared
                .model_load_failed
                .store(result.is_err(), Ordering::SeqCst);
            match result {
                Ok(worker) => {
                    let backend = worker.backend().to_owned();
                    *slot = Some((model, worker));
                    *lock(&shared.worker_used) = Instant::now();
                    if announce {
                        shared.set_status(format!(
                            "Ready for offline dictation ({backend} inference)."
                        ));
                    }
                }
                Err(error) if std::env::var("MUMBL_ASR_BACKEND").is_ok() => {
                    shared.set_error(format!("Could not load {selected} with the backend MUMBL_ASR_BACKEND asks for. Change or unset it and restart Mumbl. {error:#}"));
                    if announce {
                        shared.set_status("Model unavailable. Check MUMBL_ASR_BACKEND.");
                    }
                }
                Err(error) if device != mumbl_core::ComputeDevice::Auto => {
                    shared.set_error(format!("Could not load {selected} on the {}. Set Settings → Audio → Compute to Automatic, or open Dictation → All models to repair it. {error:#}", device.label()));
                    if announce {
                        shared.set_status("Model unavailable. Check Settings → Audio → Compute.");
                    }
                }
                Err(error) => {
                    shared.set_error(format!("Could not load {selected}. Open Dictation → All models to repair it. {error:#}"));
                    if announce {
                        shared.set_status("Model unavailable. Open Dictation → All models.");
                    }
                }
            }
        });
    }

    /// Frees the resident worker once it has been idle for
    /// `unload_idle_minutes`. The next dictation loads it again.
    pub(crate) fn unload_idle_worker(&self) -> bool {
        // A transcription or model load holds the slot; never wait for it.
        let Ok(mut slot) = self.worker.try_lock() else {
            return false;
        };
        let Some(minutes) = lock(&self.config).unload_idle_minutes.filter(|&m| m > 0) else {
            return false;
        };
        // Hold the machine so a take can't start between the check and the status.
        let machine = lock(&self.machine);
        if slot.is_none()
            || phase_busy(machine.phase())
            || lock(&self.worker_used).elapsed() < Duration::from_secs(u64::from(minutes) * 60)
        {
            return false;
        }
        let old = slot.take();
        {
            // Keep the last take's outcome; only replace the "Ready" line.
            let mut status = lock(&self.status);
            if status.starts_with("Ready for offline dictation") {
                *status = "Model unloaded while idle. It loads again when you dictate.".into();
            }
        }
        drop(machine);
        drop(slot);
        // Stopping the worker waits for it to exit; do that unlocked.
        drop(old);
        self.repaint();
        true
    }

    pub(crate) fn activate_model(self: &Arc<Self>, model: &str) -> Result<()> {
        if !mumbl_asr::model_path(model).is_file() {
            bail!("model '{model}' is not installed")
        }
        self.reload_worker("Finish dictating, then choose Use in All models.", |c| {
            c.model = model.to_owned()
        })
    }

    /// Switch between GPU and CPU inference, reloading the model on the new worker.
    pub(crate) fn set_compute_device(
        self: &Arc<Self>,
        device: mumbl_core::ComputeDevice,
    ) -> Result<()> {
        let model = mumbl_asr::model_path(&lock(&self.config).model);
        if device == mumbl_core::ComputeDevice::Gpu && !mumbl_asr::gpu_worker_installed(&model) {
            bail!("This Mumbl was installed without GPU support.")
        }
        self.reload_worker("Finish dictating, then change Compute.", |c| {
            c.compute_device = device
        })
    }

    fn reload_worker(
        self: &Arc<Self>,
        busy: &str,
        change: impl FnOnce(&mut UserConfig),
    ) -> Result<()> {
        // A cancelled pump can still be waiting for worker startup. Never
        // hold the recording gate while waiting for it to release the slot.
        let mut slot = lock(&self.worker);
        let session = lock(&self.session_gate);
        if phase_busy(lock(&self.machine).phase()) {
            bail!("{busy}")
        }
        self.update_config(change)?;
        let model = lock(&self.config).model.clone();
        self.worker_generation.fetch_add(1, Ordering::SeqCst);
        self.model_load_failed.store(false, Ordering::SeqCst);
        let old = slot.take();
        drop(slot);
        drop(session);
        drop(old);
        // A missing model keeps its own status; it loads once installed.
        if mumbl_asr::model_path(&model).is_file() {
            self.set_status(format!("Loading {model} for offline dictation…"));
            self.prewarm_worker(true);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, process::Command, sync::Barrier};

    #[test]
    fn terminal_dictations_do_not_continue_the_previous_one() {
        let window = Some("42".to_owned());
        let last = Delivered {
            window: window.clone(),
            at: Instant::now(),
            text: "Hello.".into(),
        };
        assert_eq!(
            continuation(Some(&last), &window, false).as_deref(),
            Some("Hello.")
        );
        assert_eq!(continuation(Some(&last), &window, true), None);
        assert_eq!(continuation(Some(&last), &Some("7".into()), false), None);
    }

    fn isolated_shared(path: PathBuf) -> Arc<Shared> {
        let mut shared = Shared::from_parts(
            UserConfig::default(),
            path.clone(),
            Vec::new(),
            None,
            "Idle",
        );
        shared.config_path = path.with_extension("config");
        Arc::new(shared)
    }

    #[test]
    fn an_idle_worker_unloads_only_after_the_chosen_minutes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shared = isolated_shared(dir.path().join("history.jsonl"));
        let worker = dir.path().join("fake-worker");
        fs::write(
            &worker,
            "#!/bin/sh\nprintf '%s\\n' '{\"id\":0,\"ok\":true,\"text\":\"ready:test\",\"error\":null}'\ncat >/dev/null\n",
        )
        .unwrap();
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
        let model = dir.path().join("model.bin");
        // A test forking in parallel can briefly hold the new script open
        // (ETXTBSY, see #28), so retry the spawn.
        let spawn = || {
            (0..50)
                .find_map(|_| {
                    WorkerClient::spawn(&worker, &model)
                        .inspect_err(|_| thread::sleep(Duration::from_millis(20)))
                        .ok()
                })
                .expect("fake worker starts")
        };
        *lock(&shared.worker) = Some((model.clone(), spawn()));
        let idle_for = |minutes: u64| {
            *lock(&shared.worker_used) = Instant::now() - Duration::from_secs(minutes * 60);
        };

        // Off by default, even after hours idle.
        idle_for(600);
        assert!(!shared.unload_idle_worker());
        lock(&shared.config).unload_idle_minutes = Some(15);
        idle_for(14);
        assert!(!shared.unload_idle_worker());
        // A take in progress keeps the model loaded.
        idle_for(16);
        lock(&shared.machine).start().unwrap();
        assert!(!shared.unload_idle_worker());
        lock(&shared.machine).cancel();
        // So does a transcription holding the slot.
        let slot = lock(&shared.worker);
        assert!(!shared.unload_idle_worker());
        drop(slot);
        shared.set_status("Dictation failed; no text was inserted.");
        assert!(shared.unload_idle_worker());
        assert!(lock(&shared.worker).is_none());
        assert!(!shared.unload_idle_worker());
        // The last take's outcome stays visible.
        assert_eq!(
            *lock(&shared.status),
            "Dictation failed; no text was inserted."
        );

        *lock(&shared.worker) = Some((model.clone(), spawn()));
        shared.set_status("Ready for offline dictation (cpu inference).");
        // A hand-edited 0 means never, not "right away".
        lock(&shared.config).unload_idle_minutes = Some(0);
        assert!(!shared.unload_idle_worker());
        lock(&shared.config).unload_idle_minutes = Some(15);
        assert!(shared.unload_idle_worker());
        assert!(lock(&shared.status).starts_with("Model unloaded while idle"));
    }

    #[test]
    fn a_cancelled_request_is_not_retried_on_another_worker() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shared = isolated_shared(dir.path().join("history.jsonl"));
        let worker = dir.path().join("fake-worker");
        let received = dir.path().join("received");
        fs::write(
            &worker,
            format!(
                "#!/bin/sh\nprintf '%s\\n' '{{\"id\":0,\"ok\":true,\"text\":\"ready:test\",\"error\":null}}'\nIFS= read -r request\n: >'{}'\ncat >/dev/null\n",
                received.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
        let model = dir.path().join("model.bin");
        // ETXTBSY, as in an_idle_worker_unloads_only_after_the_chosen_minutes.
        let client = (0..50)
            .find_map(|_| {
                WorkerClient::spawn(&worker, &model)
                    .inspect_err(|_| thread::sleep(Duration::from_millis(20)))
                    .ok()
            })
            .expect("fake worker starts");
        *lock(&shared.worker) = Some((model.clone(), client));
        let id = lock(&shared.machine).start().unwrap();
        let request = WorkerRequest::whole_file(id, dir.path().join("audio.raw"), None);
        let error = thread::scope(|scope| {
            let result = scope.spawn(|| shared.transcribe_with_worker(&model, &request));
            while !received.exists() && !result.is_finished() {
                thread::sleep(Duration::from_millis(5));
            }
            lock(&shared.machine).cancel();
            result.join().unwrap().unwrap_err()
        });
        // A retry would fail on the missing model file instead.
        assert_eq!(error.to_string(), "inference request was cancelled");
        assert!(lock(&shared.worker).is_none());
    }

    #[test]
    fn a_pinned_microphone_or_the_setting_decides_the_bluetooth_fallback() {
        let shared = isolated_shared(tempfile::tempdir().unwrap().path().join("h.jsonl"));
        let mut config = UserConfig::default();
        assert_eq!(shared.capture_source(&config), None);
        *lock(&shared.bluetooth_fallback) = Some("alsa_input.usb-mic".into());
        assert_eq!(
            shared.capture_source(&config).as_deref(),
            Some("alsa_input.usb-mic")
        );
        config.avoid_bluetooth_microphone = false;
        assert_eq!(shared.capture_source(&config), None);
        config.microphone = Some("bluez_input.headset".into());
        config.avoid_bluetooth_microphone = true;
        assert_eq!(
            shared.capture_source(&config).as_deref(),
            Some("bluez_input.headset")
        );
    }

    fn transcript(id: u64) -> mumbl_core::Transcript {
        mumbl_core::Transcript {
            session_id: id,
            raw: format!("raw {id}"),
            cleaned: format!("clean {id}"),
            raw_take: false,
        }
    }

    #[test]
    fn copy_last_preserves_delivery_boundaries_including_a_standalone_newline() {
        let dir = tempfile::tempdir().unwrap();
        let shared = isolated_shared(dir.path().join("history.jsonl"));
        shared.update_config(|c| c.keep_history = true).unwrap();
        for cleaned in ["\n", " next sentence.", "\n- second item", "Heading\n\n"] {
            let mut result = transcript(1);
            result.cleaned = cleaned.into();
            shared.remember(&result, None, None, true);
            assert_eq!(shared.last_text().unwrap(), cleaned);
        }
        let restarted = Shared::from_files(
            shared.config_path.clone(),
            shared.history_path.clone(),
            None,
        );
        assert_eq!(*lock(&restarted.history), *lock(&shared.history));
        assert!(restarted.last_text().is_err());
    }

    #[test]
    fn history_retention_drops_expired_transcripts_on_load_and_from_disk() {
        use crate::history::{HistoryEntry, append_to, load_from, now_ms};
        let dir = tempfile::tempdir().unwrap();
        let shared = isolated_shared(dir.path().join("history.jsonl"));
        shared
            .update_config(|c| {
                c.keep_history = true;
                c.history_keep_for = mumbl_core::HistoryKeepFor::Week;
            })
            .unwrap();
        let day = 86_400_000;
        let old = |at, text: &str| HistoryEntry {
            at,
            text: text.into(),
            raw: String::new(),
            app: None,
            model: None,
            raw_take: false,
            memory_only: false,
        };
        append_to(&shared.history_path, &old(now_ms() - 8 * day, "stale")).unwrap();
        append_to(&shared.history_path, &old(now_ms() - 6 * day, "recent")).unwrap();
        let restarted = Shared::from_files(
            shared.config_path.clone(),
            shared.history_path.clone(),
            None,
        );
        let texts = |entries: &[HistoryEntry]| -> Vec<String> {
            entries.iter().map(|e| e.text.clone()).collect()
        };
        assert_eq!(texts(&lock(&restarted.history)), ["recent"]);
        // Loading leaves the file alone; prune_history then rewrites it.
        assert_eq!(load_from(&shared.history_path).len(), 2);
        restarted.prune_history().unwrap();
        assert_eq!(texts(&load_from(&shared.history_path)), ["recent"]);
        restarted.remember(&transcript(1), None, None, true);
        assert_eq!(
            texts(&load_from(&shared.history_path)),
            ["recent", "clean 1"]
        );
        // Shortening retention prunes memory and disk right away.
        restarted
            .update_config(|c| c.history_keep_for = mumbl_core::HistoryKeepFor::Day)
            .unwrap();
        restarted.prune_history().unwrap();
        assert_eq!(texts(&lock(&restarted.history)), ["clean 1"]);
        assert_eq!(texts(&load_from(&shared.history_path)), ["clean 1"]);
        assert_eq!(restarted.last_text().unwrap(), "clean 1");
        // An expired row past the 500 cap is still found and deleted.
        let path = &shared.history_path;
        crate::history::delete_at(path).unwrap();
        append_to(path, &old(now_ms() - 2 * day, "stale")).unwrap();
        for i in 0..crate::history::MAX_ENTRIES {
            append_to(path, &old(now_ms() - 1000 + i as i64, "recent")).unwrap();
        }
        let capped = Shared::from_files(shared.config_path.clone(), path.clone(), None);
        assert!(capped.expired_on_disk());
        capped.prune_history().unwrap();
        assert!(!capped.expired_on_disk());
        let on_disk = crate::history::read_all(path).unwrap();
        assert_eq!(on_disk.len(), crate::history::MAX_ENTRIES);
        assert!(on_disk.iter().all(|e| e.text == "recent"));
        // So is one the cap hid before it expired: at startup, or when a session-only
        // take trims memory without rewriting the file.
        for trimmed_at_startup in [true, false] {
            let set_keep_for = |shared: &Shared, keep_for| {
                shared
                    .update_config(|c| c.history_keep_for = keep_for)
                    .unwrap();
            };
            set_keep_for(&capped, mumbl_core::HistoryKeepFor::Forever);
            crate::history::delete_at(path).unwrap();
            append_to(path, &old(now_ms() - 2 * day, "stale")).unwrap();
            let recent = crate::history::MAX_ENTRIES - usize::from(!trimmed_at_startup);
            for i in 0..recent {
                append_to(path, &old(now_ms() - 1000 + i as i64, "recent")).unwrap();
            }
            let hidden = Shared::from_files(shared.config_path.clone(), path.clone(), None);
            if !trimmed_at_startup {
                assert!(!hidden.expired_on_disk());
                hidden.remember(&transcript(1), None, None, false);
            }
            hidden.prune_history().unwrap();
            assert_eq!(crate::history::read_all(path).unwrap()[0].text, "stale");
            set_keep_for(&hidden, mumbl_core::HistoryKeepFor::Day);
            hidden.prune_history().unwrap();
            assert!(!hidden.expired_on_disk());
            let on_disk = crate::history::read_all(path).unwrap();
            assert_eq!(on_disk.len(), recent);
            assert!(on_disk.iter().all(|e| e.text == "recent"));
        }
        // Once the newest transcript expires, copy-last has nothing to copy.
        let mut history = lock(&restarted.history);
        restarted
            .drop_expired_history(&mut history, now_ms() + 2 * day)
            .unwrap();
        assert!(history.is_empty());
        drop(history);
        assert!(restarted.last_text().is_err());
        assert!(load_from(&shared.history_path).is_empty());
    }

    #[test]
    fn clearing_history_removes_the_copy_last_source() {
        let dir = tempfile::tempdir().unwrap();
        let shared = isolated_shared(dir.path().join("history.jsonl"));
        let mut machine = lock(&shared.machine);
        let id = machine.start().unwrap();
        machine.transition(id, SessionPhase::Finalizing).unwrap();
        machine.transition(id, SessionPhase::Transcribing).unwrap();
        let result = machine
            .finish(id, "test phrase".into(), &[], &Default::default())
            .unwrap();
        drop(machine);
        shared.remember(&result, None, None, false);
        assert_eq!(shared.last_text().unwrap(), "Test phrase.");
        shared.clear_history(None).unwrap();
        assert!(
            shared
                .copy_last()
                .unwrap_err()
                .to_string()
                .contains("no transcript")
        );
    }

    #[test]
    fn transform_finishing_after_clear_becomes_the_new_copy_last_source() {
        let dir = tempfile::tempdir().unwrap();
        let shared = isolated_shared(dir.path().join("history.jsonl"));
        shared.remember(&transcript(0), None, None, false);
        let mut machine = lock(&shared.machine);
        let id = machine.start().unwrap();
        machine.transition(id, SessionPhase::Finalizing).unwrap();
        machine.transition(id, SessionPhase::Transcribing).unwrap();
        let mut result = machine
            .finish(id, "original".into(), &[], &Default::default())
            .unwrap();
        machine.transition(id, SessionPhase::Transforming).unwrap();
        drop(machine);
        shared.clear_history(None).unwrap();
        assert!(shared.last_text().is_err());
        result.cleaned = "Transformed.".to_owned();
        lock(&shared.machine).finish_transform(id).unwrap();
        shared.remember(&result, None, None, false);
        assert_eq!(shared.last_text().unwrap(), result.cleaned);
    }

    #[test]
    fn native_copy_reserves_the_clipboard_through_backend_output_without_blocking_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let shared = isolated_shared(dir.path().join("history.jsonl"));
        let ctx = egui::Context::default();
        let mut reservation = None;
        let mut output = ctx.run_ui(
            egui::RawInput {
                events: vec![egui::Event::Copy],
                ..Default::default()
            },
            |ui| {
                if reservation.is_none() {
                    reservation = shared.reserve_clipboard(ui);
                }
            },
        );
        output.textures_delta.clear();
        assert!(reservation.is_some());
        assert!(shared.clipboard.try_lock().is_err());
        assert!(shared.delivery_gate.try_lock().is_ok());
        shared.cancel();
        drop(reservation);
        assert!(shared.clipboard.try_lock().is_ok());
    }

    #[test]
    fn selection_is_rechecked_under_the_delivery_locks() {
        let dir = tempfile::tempdir().unwrap();
        let shared = isolated_shared(dir.path().join("history.jsonl"));
        for (current, input, expected_change) in [
            (Some("original"), 42, false),
            (Some("replacement"), 42, true),
            (None, 42, true),
            (Some("original"), 43, true), // X11 kept stale PRIMARY text.
        ] {
            shared.last_deselect_input.store(42, Ordering::SeqCst);
            let delivery = shared.begin_delivery();
            let changed = delivery.selection_changed("original", 42, || {
                assert!(shared.clipboard.try_lock().is_err());
                assert!(shared.delivery_gate.try_lock().is_err());
                shared.last_deselect_input.store(input, Ordering::SeqCst);
                current.map(str::to_owned)
            });
            assert_eq!(changed, expected_change);
            assert!(shared.clipboard.try_lock().is_err());
        }
    }

    #[test]
    fn manual_copy_cannot_replace_the_clipboard_during_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let shared = isolated_shared(dir.path().join("history.jsonl"));
        let _delivery = shared.begin_delivery();
        assert!(
            shared
                .copy_manually("private")
                .unwrap_err()
                .to_string()
                .contains("delivering")
        );
    }

    #[test]
    fn fresh_profiles_use_parakeet_and_saved_whisper_profiles_keep_their_language() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let load = || Shared::from_files(path.clone(), dir.path().join("history.jsonl"), None);
        let fresh = load();
        assert_eq!(lock(&fresh.config).model, mumbl_asr::PARAKEET_MODEL);
        assert_eq!(lock(&fresh.config).model, mumbl_asr::DEFAULT_MODEL);
        assert!(!path.exists());
        fs::write(&path, r#"{"model":"large-v3-turbo-q5_0","language":"fr"}"#).unwrap();
        let existing = load();
        let config = lock(&existing.config);
        assert_eq!(config.model, mumbl_asr::WHISPER_TURBO_Q5);
        assert_eq!(config.language.as_deref(), Some("fr"));
    }

    #[test]
    fn new_and_legacy_profiles_use_automatic_paste() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let load = || Shared::from_files(path.clone(), dir.path().join("history.jsonl"), None);
        assert!(load().automatic_paste_allowed());
        fs::write(
            &path,
            r#"{"model":"tiny.en","automatic_delivery":false,"tap_to_toggle":true}"#,
        )
        .unwrap();
        let shared = load();
        assert!(shared.automatic_paste_allowed());
        shared.mark_dictated();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["automatic_delivery"], true);
        let reloaded = load();
        assert!(reloaded.automatic_paste_allowed());
        let config = lock(&reloaded.config);
        assert!(config.tap_to_toggle && config.has_dictated);
        assert_eq!(config.model, "tiny.en");
    }

    #[test]
    fn invalid_config_survives_initial_setup_and_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, b"{invalid").unwrap();
        let shared = Shared::from_files(path.clone(), dir.path().join("history.jsonl"), None);
        assert!(
            lock(&shared.error)
                .as_deref()
                .unwrap()
                .contains("Automatic paste is off")
        );
        assert!(!shared.automatic_paste_allowed());
        shared.mark_dictated();
        assert!(shared.update_config(|c| c.tap_to_toggle = true).is_err());
        assert_eq!(fs::read(path).unwrap(), b"{invalid");
    }

    #[test]
    fn one_unreadable_setting_resets_only_itself_and_newer_keys_survive_saves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        // As a newer build might write it: an unknown mode and an unknown key.
        let original = br#"{"model":"tiny.en","vocabulary":["Mumbl"],"tap_to_toggle":true,
            "transforms":{"mode":"future_mode"},"future_setting":{"on":true}}"#;
        fs::write(&path, original).unwrap();
        let load = || Shared::from_files(path.clone(), dir.path().join("history.jsonl"), None);
        let shared = load();
        assert!(shared.automatic_paste_allowed());
        let notice = lock(&shared.error).clone().unwrap();
        assert!(notice.contains("transforms"), "{notice}");
        {
            let config = lock(&shared.config);
            assert_eq!(config.model, "tiny.en");
            assert_eq!(config.vocabulary, ["Mumbl"]);
            assert!(config.tap_to_toggle);
        }
        let backup = path.with_extension("json.unreadable");
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert_eq!(
            fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o600
        );

        shared.update_config(|c| c.has_dictated = true).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["future_setting"]["on"], true);
        assert_eq!(saved["has_dictated"], true);
        // The next launch reads the repaired file cleanly, and the backup is reused.
        let reloaded = load();
        assert!(lock(&reloaded.error).is_none());
        assert!(lock(&reloaded.config).tap_to_toggle);
    }

    #[test]
    fn an_unreadable_shortcut_mode_is_replaced_by_the_next_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(
            &path,
            br#"{"model":"tiny.en","shortcut_mode":"future_mode"}"#,
        )
        .unwrap();
        let load = || Shared::from_files(path.clone(), dir.path().join("history.jsonl"), None);
        let shared = load();
        assert!(
            lock(&shared.error)
                .clone()
                .unwrap()
                .contains("shortcut_mode")
        );
        shared.update_config(|c| c.has_dictated = true).unwrap();
        let reloaded = load();
        assert!(lock(&reloaded.error).is_none());
        assert!(!reloaded.config_load_failed);
        assert_eq!(
            lock(&reloaded.config).shortcut_mode(),
            mumbl_core::ShortcutMode::Hold
        );
    }

    #[test]
    fn busy_start_preserves_the_existing_delivery_target() {
        let dir = tempfile::tempdir().unwrap();
        let shared = isolated_shared(dir.path().join("history.jsonl"));
        let id = lock(&shared.machine).start().unwrap();
        lock(&shared.machine)
            .transition(id, SessionPhase::Finalizing)
            .unwrap();
        lock(&shared.machine)
            .transition(id, SessionPhase::Transcribing)
            .unwrap();
        lock(&shared.machine)
            .transition(id, SessionPhase::Transforming)
            .unwrap();
        let original = mumbl_platform::FocusTarget {
            window_id: "original-window".into(),
            app_name: Some("Original app".into()),
        };
        *lock(&shared.focus_target) = Some(original.clone());
        *lock(&shared.last_app) = original.app_name.clone();
        assert!(shared.start_recording().is_err());
        assert_eq!(*lock(&shared.focus_target), Some(original.clone()));
        assert_eq!(*lock(&shared.last_app), original.app_name);
        assert_eq!(lock(&shared.machine).id(), id);
    }

    #[test]
    fn deleting_one_entry_updates_memory_disk_and_copy_last() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let shared = isolated_shared(path.clone());
        lock(&shared.config).keep_history = true;
        for id in 1..=3 {
            shared.remember(&transcript(id), None, Some("tiny.en".into()), true);
        }
        // A session-only take sharing the newest entry's millisecond.
        shared.remember(&transcript(4), None, None, false);
        let history = || lock(&shared.history).clone();
        let texts = |entries: &[crate::history::HistoryEntry]| {
            entries.iter().map(|e| e.text.clone()).collect::<Vec<_>>()
        };
        let mut session_only = history()[3].clone();
        session_only.at = history()[2].at;
        lock(&shared.history)[3].at = session_only.at;

        // Deleting a session-only entry leaves the saved file alone.
        shared.delete_history_entry(&session_only).unwrap();
        assert_eq!(texts(&history()), ["clean 1", "clean 2", "clean 3"]);
        assert!(shared.last_text().is_err(), "copy-last must not fall back");

        // A failed rewrite keeps the entry everywhere, so Delete can be retried.
        let middle = history()[1].clone();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
        let failed = shared.delete_history_entry(&middle);
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        // Root ignores directory permissions.
        if unsafe { libc::geteuid() } != 0 {
            assert!(failed.is_err());
            assert_eq!(history().len(), 3);
            assert_eq!(crate::history::load_from(&path), history());
            shared.delete_history_entry(&middle).unwrap();
        }
        shared.remember(&transcript(5), None, None, true);
        assert_eq!(texts(&history()), ["clean 1", "clean 3", "clean 5"]);
        assert_eq!(crate::history::load_from(&path), history());
        assert_eq!(history()[1].model.as_deref(), Some("tiny.en"));
        assert_eq!(shared.last_text().unwrap(), "clean 5");
        assert!(shared.delete_history_entry(&middle).is_err());

        // Saved takes that failed to load into memory survive a delete.
        let unloaded = crate::history::HistoryEntry {
            text: "not in memory".into(),
            ..history()[0].clone()
        };
        crate::history::append_to(&path, &unloaded).unwrap();
        shared.delete_history_entry(&history()[0].clone()).unwrap();
        assert_eq!(
            texts(&crate::history::load_from(&path)),
            ["clean 3", "clean 5", "not in memory"]
        );
    }

    #[test]
    fn history_persists_only_when_enabled_at_start_and_completion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let shared = isolated_shared(path.clone());

        shared.remember(&transcript(1), None, None, false);
        assert!(!path.exists());
        lock(&shared.config).keep_history = true;
        shared.remember(&transcript(2), None, None, false);
        assert!(!path.exists());
        shared.remember(&transcript(3), None, None, true);
        assert_eq!(crate::history::load_from(&path).len(), 1);

        lock(&shared.config).keep_history = false;
        shared.clear_history(None).unwrap();
        shared.remember(&transcript(4), None, None, true);
        assert!(!path.exists());
        assert_eq!(lock(&shared.history).len(), 1);
    }

    #[test]
    fn trimming_history_keeps_opted_out_transcripts_in_memory_only() {
        use crate::history::{HistoryEntry, MAX_ENTRIES};

        for (keep_at_start, keep_at_completion) in [(false, false), (false, true), (true, false)] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("history.jsonl");
            let shared = isolated_shared(path.clone());
            lock(&shared.config).keep_history = keep_at_completion;
            shared.remember(&transcript(1), None, None, keep_at_start);
            shared.remember(&transcript(2), None, None, keep_at_start);

            lock(&shared.config).keep_history = true;
            for id in 3..=MAX_ENTRIES as u64 + 1 {
                shared.remember(&transcript(id), None, None, true);
            }

            let history = lock(&shared.history);
            assert_eq!(history.len(), MAX_ENTRIES);
            assert_eq!(history[0].text, "clean 2");
            let saved: Vec<HistoryEntry> = fs::read_to_string(&path)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(saved.len(), MAX_ENTRIES - 1);
            assert_eq!(saved, history[1..]);
        }
    }

    #[test]
    fn clear_and_completed_dictation_leave_disk_and_memory_consistent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let shared = isolated_shared(path.clone());
        lock(&shared.config).keep_history = true;

        for id in 0..20 {
            shared.clear_history(None).unwrap();
            let barrier = Arc::new(Barrier::new(3));
            let writer = {
                let shared = shared.clone();
                let barrier = barrier.clone();
                thread::spawn(move || {
                    barrier.wait();
                    shared.remember(&transcript(id), None, None, true);
                })
            };
            let clearer = {
                let shared = shared.clone();
                let barrier = barrier.clone();
                thread::spawn(move || {
                    barrier.wait();
                    shared.clear_history(None).unwrap();
                })
            };
            barrier.wait();
            writer.join().unwrap();
            clearer.join().unwrap();
            assert_eq!(*lock(&shared.history), crate::history::load_from(&path));
        }
    }

    #[test]
    fn a_missing_model_refuses_to_start_recording() {
        const CHILD_HOME: &str = "MUMBL_NO_MODEL_TEST_HOME";
        if std::env::var_os(CHILD_HOME).is_none() {
            let dir = tempfile::tempdir().unwrap();
            // A fake parec on an isolated PATH shows whether capture started.
            let parec = dir.path().join("parec");
            fs::write(
                &parec,
                "#!/bin/sh\n: > \"${0%/*}/recorded\"\nexec /bin/sleep 5\n",
            )
            .unwrap();
            fs::set_permissions(&parec, fs::Permissions::from_mode(0o700)).unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session::tests::a_missing_model_refuses_to_start_recording",
                ])
                .env(CHILD_HOME, dir.path())
                .env("PATH", dir.path())
                .env("XDG_DATA_HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(!dir.path().join("recorded").exists(), "parec started");
            return;
        }
        let home = PathBuf::from(std::env::var(CHILD_HOME).unwrap());
        let shared = isolated_shared(home.join("history.jsonl"));
        let error = shared.start_take(false).unwrap_err();
        assert!(error.to_string().contains("Speech model"), "{error}");
        assert!(
            lock(&shared.selection_note)
                .as_ref()
                .is_some_and(|n| n.failed)
        );
        assert!(
            lock(&shared.error)
                .as_ref()
                .is_some_and(|e| e.contains("Speech model"))
        );
        assert_eq!(lock(&shared.machine).phase(), SessionPhase::Idle);
        assert!(lock(&shared.recorder).is_none());
    }

    #[test]
    fn chunk_pump_uses_worker_context_and_finishes_session() {
        const CHILD_HOME: &str = "MUMBL_CHUNK_PUMP_TEST_HOME";
        if std::env::var_os(CHILD_HOME).is_none() {
            let dir = tempfile::tempdir().unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session::tests::chunk_pump_uses_worker_context_and_finishes_session",
                ])
                .env(CHILD_HOME, dir.path())
                .env("XDG_DATA_HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        // Whisper carries the previous phrase into the next chunk as a prompt.
        let config = UserConfig {
            model: mumbl_asr::WHISPER_TURBO_Q5.into(),
            vocabulary: vec!["Kubernetes".into()],
            live_text: true,
            ..UserConfig::default()
        };
        let model = mumbl_asr::model_path(&config.model);
        fs::create_dir_all(model.parent().unwrap()).unwrap();
        fs::write(&model, b"fake model").unwrap();
        let home = PathBuf::from(std::env::var(CHILD_HOME).unwrap());
        let worker = home.join("fake-worker");
        fs::write(
            &worker,
            "#!/bin/sh\nprintf '%s\\n' '{\"id\":0,\"ok\":true,\"text\":\"ready:test\",\"error\":null}'\nIFS= read -r first || exit 1\ncase \"$first\" in *'\"vocabulary\":[\"Kubernetes\"]'*) ;; *) exit 1 ;; esac\nprintf '%s\\n' '{\"id\":1,\"chunk\":0,\"ok\":true,\"text\":\"Hello.\",\"error\":null}'\nIFS= read -r second || exit 1\ncase \"$second\" in *'\"initial_prompt\":\"Hello.\"'*) ;; *) exit 1 ;; esac\nprintf '%s\\n' '{\"id\":1,\"chunk\":1,\"ok\":true,\"text\":\"world.\",\"error\":null}'\n",
        )
        .unwrap();
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
        let shared = Arc::new(Shared::new());
        *lock(&shared.worker) =
            Some((model.clone(), WorkerClient::spawn(&worker, &model).unwrap()));
        let id = lock(&shared.machine).start().unwrap();
        let audio = home.join("audio.raw");
        fs::write(&audio, vec![0_u8; 12_800]).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        for index in 0..2 {
            sender
                .send(Chunk {
                    index,
                    byte_offset: u64::from(index) * 6400,
                    byte_length: 6400,
                    speech_start_ms: i64::from(index) * 300,
                    speech_end_ms: i64::from(index) * 300 + 200,
                })
                .unwrap();
        }
        drop(sender);
        let pieces = shared.pump_chunks(id, receiver, &audio, &config).unwrap();
        assert_eq!(pieces.len(), 2);
        // Phrases committed while recording show as live text, until it stops.
        assert_eq!(shared.live_text().as_deref(), Some("Hello. world."));
        {
            let mut machine = lock(&shared.machine);
            machine.transition(id, SessionPhase::Finalizing).unwrap();
            machine.transition(id, SessionPhase::Transcribing).unwrap();
        }
        assert_eq!(shared.live_text(), None);
        let raw = mumbl_core::join_pieces(&pieces);
        assert_eq!(raw, "Hello. world.");
        let result = lock(&shared.machine)
            .finish(id, raw, &[], &config.text_cleanup)
            .unwrap();
        assert_eq!(result.cleaned, "Hello. World.");
    }

    #[test]
    fn live_text_shows_only_the_recording_take() {
        let dir = tempfile::tempdir().unwrap();
        let shared = isolated_shared(dir.path().join("history.jsonl"));
        let piece = |text: &str| SpokenPiece {
            start_ms: 0,
            end_ms: 100,
            text: text.into(),
        };
        let first = lock(&shared.machine).start().unwrap();
        shared.publish_live_text(first, &[piece("one"), piece("two")]);
        assert_eq!(shared.live_text().as_deref(), Some("one two"));
        lock(&shared.machine).cancel();
        let second = lock(&shared.machine).start().unwrap();
        // An old take's late phrase never shows on the new take.
        assert_eq!(shared.live_text(), None);
        shared.publish_live_text(first, &[piece("stale")]);
        assert_eq!(shared.live_text(), None);
        shared.publish_live_text(second, &[piece("fresh")]);
        assert_eq!(shared.live_text().as_deref(), Some("fresh"));
    }

    #[test]
    fn live_tail_keeps_whole_words_of_multibyte_text() {
        assert_eq!(live_tail("  short\n\ntext ", 60), "short text");
        assert_eq!(live_tail("one two three", 8), "three");
        assert_eq!(live_tail("one two three", 9), "two three");
        assert_eq!(live_tail("one two three", 10), "two three");
        assert_eq!(live_tail("café crème brûlée", 8), "brûlée");
        assert_eq!(live_tail("日本語のテキスト", 4), "テキスト");
        assert_eq!(live_tail("abcdef", 3), "def");
        assert_eq!(live_tail("", 4), "");
    }

    #[test]
    fn recording_just_over_the_cap_is_still_delivered() {
        const CHILD_HOME: &str = "MUMBL_OVER_CAP_TEST_HOME";
        if std::env::var_os(CHILD_HOME).is_none() {
            let dir = tempfile::tempdir().unwrap();
            // A fake xclip on an isolated PATH catches the delivered text
            // without touching the real clipboard.
            let clip = dir.path().join("xclip");
            fs::write(
                &clip,
                format!(
                    "#!/bin/sh\nIFS= read -r line\nprintf '%s' \"$line\" > '{}'\n",
                    dir.path().join("clipboard").display()
                ),
            )
            .unwrap();
            fs::set_permissions(&clip, fs::Permissions::from_mode(0o700)).unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session::tests::recording_just_over_the_cap_is_still_delivered",
                ])
                .env(CHILD_HOME, dir.path())
                .env("PATH", dir.path())
                .env_remove("XDG_SESSION_TYPE")
                .env("XDG_DATA_HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                fs::read_to_string(dir.path().join("clipboard")).unwrap(),
                "Hello world."
            );
            return;
        }

        let home = PathBuf::from(std::env::var(CHILD_HOME).unwrap());
        let shared = isolated_shared(home.join("history.jsonl"));
        let id = lock(&shared.machine).start().unwrap();
        lock(&shared.machine)
            .transition(id, SessionPhase::Finalizing)
            .unwrap();
        let buffer = Arc::new(mumbl_audio::CaptureBuffer::new_in(&home).unwrap());
        fs::write(buffer.path(), vec![0_u8; 6400]).unwrap();
        let recording = mumbl_audio::Recording {
            buffer,
            // What Recorder::stop reports after the overlay's auto-stop.
            duration: Duration::from_secs(mumbl_core::MAX_RECORDING_SECONDS)
                + Duration::from_millis(250),
            bytes: 6400,
        };
        let config = UserConfig {
            save_audio_snippets: true,
            ..UserConfig::default()
        };
        lock(&shared.config).save_audio_snippets = true;
        let pump = thread::spawn(move || {
            let piece = SpokenPiece {
                text: "hello world".into(),
                start_ms: 0,
                end_ms: 1000,
            };
            (Ok(vec![piece]), config)
        });
        shared
            .finish_recording(id, Ok(recording), Some(pump))
            .unwrap();
        assert_eq!(lock(&shared.history)[0].text, "Hello world.");
        assert_eq!(lock(&shared.machine).phase(), SessionPhase::Idle);
        let (_, snippet) = lock(&shared.last_snippet).clone().unwrap();
        shared.cancel(); // The desktop calls cancel on exit.
        assert!(snippet.is_file());
    }

    /// Delivers a take that was recognised as `text`.
    fn dictate(shared: &Arc<Shared>, home: &Path, text: &str, app: Option<&str>) -> Result<()> {
        let id = lock(&shared.machine).start().unwrap();
        lock(&shared.machine)
            .transition(id, SessionPhase::Finalizing)
            .unwrap();
        *lock(&shared.focus_target) = app.map(|app| mumbl_platform::FocusTarget {
            window_id: "not-x11".into(),
            app_name: Some(app.into()),
        });
        let buffer = Arc::new(mumbl_audio::CaptureBuffer::new_in(home).unwrap());
        fs::write(buffer.path(), vec![0_u8; 6400]).unwrap();
        let recording = mumbl_audio::Recording {
            buffer,
            duration: Duration::from_secs(1),
            bytes: 6400,
        };
        let (text, config) = (text.to_owned(), lock(&shared.config).clone());
        let pump = thread::spawn(move || {
            let piece = SpokenPiece {
                text,
                start_ms: 0,
                end_ms: 1000,
            };
            (Ok(vec![piece]), config)
        });
        let result = shared.finish_recording(id, Ok(recording), Some(pump));
        if result.is_err() {
            let _ = lock(&shared.machine).discard(id);
        }
        result
    }

    #[test]
    fn a_failed_transform_copies_the_original_without_pasting() {
        const CHILD_HOME: &str = "MUMBL_FAILED_TRANSFORM_TEST_HOME";
        let Some(home) = std::env::var_os(CHILD_HOME).map(PathBuf::from) else {
            // Fake wl-copy and wtype, so no test touches the real clipboard.
            let dir = tempfile::tempdir().unwrap();
            for (tool, body) in [
                ("wl-copy", "cat > \"$(dirname \"$0\")/clipboard\""),
                ("wtype", "echo \"$@\" > \"$(dirname \"$0\")/pasted\""),
            ] {
                let path = dir.path().join(tool);
                fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session::tests::a_failed_transform_copies_the_original_without_pasting",
                ])
                .env(CHILD_HOME, dir.path())
                .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
                .env("XDG_SESSION_TYPE", "wayland")
                .env("XDG_DATA_HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };

        let pasted = home.join("pasted");
        let copied = || fs::read_to_string(home.join("clipboard")).unwrap();
        let shared = isolated_shared(home.join("history.jsonl"));
        {
            let mut config = lock(&shared.config);
            config.keep_on_clipboard = true;
            config.dictation_signature = "— Voice".into();
            // No model, so every transform fails before it contacts Ollama.
            config.transforms.enabled = true;
            config.transforms.auto_apply = true;
            config.transforms.model.clear();
        }
        let failed = |speech: &str, original: &str| {
            dictate(&shared, &home, speech, None).unwrap();
            assert_eq!(copied(), original);
            assert!(!pasted.exists(), "pasted the original");
            assert_eq!(lock(&shared.machine).phase(), SessionPhase::Idle);
            assert_eq!(lock(&shared.history).last().unwrap().text, original);
            let status = lock(&shared.status).clone();
            assert!(status.starts_with("Transform failed"), "{status}");
            assert!(lock(&shared.selection_note).take().unwrap().failed);
        };
        failed("see you soon", "See you soon. — Voice");

        lock(&shared.config).transforms.auto_apply = false;
        lock(&shared.config).transforms.voice_prompt = true;
        failed(
            "rewrite this as a polite email. tell sarah I am late.",
            "Rewrite this as a polite email. Tell sarah I am late. — Voice",
        );

        // The same setup does paste when nothing has to be transformed.
        lock(&shared.config).transforms.voice_prompt = false;
        dictate(&shared, &home, "see you soon", None).unwrap();
        assert!(pasted.exists());
    }

    #[test]
    fn copy_last_recovers_only_the_delivered_result_until_cleared() {
        const CHILD_HOME: &str = "MUMBL_COPY_LAST_TEST_HOME";
        if std::env::var_os(CHILD_HOME).is_none() {
            let dir = tempfile::tempdir().unwrap();
            let clip = dir.path().join("xclip");
            fs::write(
                &clip,
                format!(
                    "#!/bin/sh\nIFS= read -r line\nprintf '%s' \"$line\" > '{}'\n",
                    dir.path().join("clipboard").display()
                ),
            )
            .unwrap();
            fs::set_permissions(&clip, fs::Permissions::from_mode(0o700)).unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session::tests::copy_last_recovers_only_the_delivered_result_until_cleared",
                ])
                .env(CHILD_HOME, dir.path())
                .env("PATH", dir.path())
                .env_remove("XDG_SESSION_TYPE")
                .env("XDG_DATA_HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let home = PathBuf::from(std::env::var(CHILD_HOME).unwrap());
        let clipboard = home.join("clipboard");
        let path = home.join("history.jsonl");
        let shared = isolated_shared(path.clone());
        lock(&shared.config).app_profiles = vec![mumbl_core::AppProfile {
            app: "Chat".into(),
            style: mumbl_core::AppStyle::Chat,
        }];
        let copied = || fs::read_to_string(&clipboard).unwrap();

        // Persistence off: copy-last recovers the Chat-styled text from memory.
        dictate(&shared, &home, "sounds good", Some("Chat")).unwrap();
        assert_eq!(copied(), "Sounds good");
        assert!(!path.exists());
        fs::write(&clipboard, "unrelated").unwrap();
        shared.copy_last().unwrap();
        assert_eq!(copied(), "Sounds good");

        // A rejected filler-only take does not replace the last result.
        assert!(is_soft_failure(
            &dictate(&shared, &home, "um uh", None).unwrap_err()
        ));
        fs::write(&clipboard, "unrelated").unwrap();
        shared.copy_last().unwrap();
        assert_eq!(copied(), "Sounds good");

        // A failed deletion still forgets the in-memory copy.
        fs::create_dir(&path).unwrap();
        assert!(shared.clear_history(None).is_err());
        fs::write(&clipboard, "unrelated").unwrap();
        assert!(shared.copy_last().is_err());
        assert_eq!(copied(), "unrelated");
    }

    #[test]
    fn spoken_clipboard_splice_and_dictation_signature_apply_during_delivery() {
        const CHILD_HOME: &str = "MUMBL_SPLICE_SIG_TEST_HOME";
        if std::env::var_os(CHILD_HOME).is_none() {
            let dir = tempfile::tempdir().unwrap();
            let clip = dir.path().join("xclip");
            fs::write(
                &clip,
                format!(
                    "#!/bin/sh\nif [ \"$1\" = -o ]; then\n  /bin/cat '{}'\n  exit\nfi\n/bin/cat > '{}'\n",
                    dir.path().join("clipboard").display(),
                    dir.path().join("clipboard").display()
                ),
            )
            .unwrap();
            fs::set_permissions(&clip, fs::Permissions::from_mode(0o700)).unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session::tests::spoken_clipboard_splice_and_dictation_signature_apply_during_delivery",
                ])
                .env(CHILD_HOME, dir.path())
                .env("PATH", dir.path())
                .env("XDG_SESSION_TYPE", "x11")
                .env("XDG_DATA_HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let home = PathBuf::from(std::env::var(CHILD_HOME).unwrap());
        let clipboard = home.join("clipboard");
        let shared = isolated_shared(home.join("history.jsonl"));
        {
            let mut config = lock(&shared.config);
            config.text_cleanup.spoken_clipboard_splice = true;
            config.dictation_signature = "— Voice".into();
        }
        let run = |speech: &str, app_name: Option<&str>, raw: bool| {
            let id = lock(&shared.machine).start().unwrap();
            lock(&shared.machine)
                .transition(id, SessionPhase::Finalizing)
                .unwrap();
            *lock(&shared.focus_target) = app_name.map(|name| mumbl_platform::FocusTarget {
                window_id: "not-x11".into(),
                app_name: Some(name.into()),
            });
            let buffer = Arc::new(mumbl_audio::CaptureBuffer::new_in(&home).unwrap());
            fs::write(buffer.path(), vec![0_u8; 6400]).unwrap();
            let recording = mumbl_audio::Recording {
                buffer,
                duration: Duration::from_secs(1),
                bytes: 6400,
            };
            let mut config = lock(&shared.config).clone();
            if raw {
                config = config.raw();
            }
            let text = speech.to_owned();
            let pump = thread::spawn(move || {
                (
                    Ok(vec![SpokenPiece {
                        text,
                        start_ms: 0,
                        end_ms: 1000,
                    }]),
                    config,
                )
            });
            shared
                .finish_recording(id, Ok(recording), Some(pump))
                .unwrap();
            fs::read_to_string(&clipboard).unwrap()
        };

        fs::write(&clipboard, "error E0425").unwrap();
        let delivered = run("please inspect my clipboard today", Some("Firefox"), false);
        assert_eq!(delivered, "Please inspect \"error E0425\" today. — Voice");
        // A raw take, right after that one in the same window, keeps the words
        // exactly as heard: no splice, signature, capitals, spacing or join.
        let delivered = run("[ -f my clipboard ] um", Some("Firefox"), true);
        assert_eq!(delivered, "[ -f my clipboard ] um");
        let marked: Vec<_> = lock(&shared.history).iter().map(|e| e.raw_take).collect();
        assert_eq!(marked, [false, true]);

        // Revoking spoken_clipboard_splice mid-recording prevents reading the clipboard at completion.
        fs::write(&clipboard, "secret-token").unwrap();
        let id = lock(&shared.machine).start().unwrap();
        lock(&shared.machine)
            .transition(id, SessionPhase::Finalizing)
            .unwrap();
        *lock(&shared.focus_target) = Some(mumbl_platform::FocusTarget {
            window_id: "not-x11".into(),
            app_name: Some("Firefox".into()),
        });
        let buffer = Arc::new(mumbl_audio::CaptureBuffer::new_in(&home).unwrap());
        fs::write(buffer.path(), vec![0_u8; 6400]).unwrap();
        let recording = mumbl_audio::Recording {
            buffer,
            duration: Duration::from_secs(1),
            bytes: 6400,
        };
        let captured_config = lock(&shared.config).clone();
        // User turns off spoken_clipboard_splice before transcription finishes.
        lock(&shared.config).text_cleanup.spoken_clipboard_splice = false;
        let pump = thread::spawn(move || {
            (
                Ok(vec![SpokenPiece {
                    text: "please inspect my clipboard now".into(),
                    start_ms: 0,
                    end_ms: 1000,
                }]),
                captured_config,
            )
        });
        shared
            .finish_recording(id, Ok(recording), Some(pump))
            .unwrap();
        let revoked = fs::read_to_string(&clipboard).unwrap();
        assert!(!revoked.contains("secret-token"), "{revoked}");
        assert!(revoked.contains("my clipboard"), "{revoked}");

        // All recognised terminals (including xterm-family) never receive the dictation signature.
        for terminal in ["Gnome Terminal", "XTerm", "UXTerm", "URxvt", "Rxvt"] {
            let term = run("git status", Some(terminal), false);
            assert_eq!(term, "Git status.", "{terminal}");
        }
    }
}

/// The speech model returned an empty transcript; treated like a too-short recording.
#[derive(Debug)]
pub(crate) struct NoSpeechDetected;

impl std::fmt::Display for NoSpeechDetected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no speech was detected")
    }
}

impl std::error::Error for NoSpeechDetected {}

/// Outcomes that should return the overlay to idle instead of showing an error.
pub(crate) fn is_soft_failure(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.is::<RecordingTooShort>() || cause.is::<NoSpeechDetected>())
}

#[derive(Default)]
struct LoadedConfig {
    config: UserConfig,
    /// Everything the file held, so keys from a newer build survive a save.
    saved: serde_json::Map<String, serde_json::Value>,
    /// Settings this build could not read and reset to their defaults.
    reset: Vec<String>,
}

fn load_config(path: &Path) -> Result<LoadedConfig> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LoadedConfig::default());
        }
        Err(error) => return Err(error.into()),
    };
    let serde_json::Value::Object(saved) = serde_json::from_slice(&bytes)? else {
        bail!("the settings file is not a JSON object")
    };
    if let Ok(config) = serde_json::from_value(serde_json::Value::Object(saved.clone())) {
        return Ok(LoadedConfig {
            config,
            saved,
            reset: Vec::new(),
        });
    }
    // One unreadable setting (say, written by a newer build) must not reset
    // the rest: keep every key that still parses, default the others.
    let serde_json::Value::Object(mut candidate) = serde_json::to_value(UserConfig::default())?
    else {
        bail!("default settings are not a JSON object")
    };
    let mut reset = Vec::new();
    for (key, value) in &saved {
        let previous = candidate.insert(key.clone(), value.clone());
        let parses =
            serde_json::from_value::<UserConfig>(serde_json::Value::Object(candidate.clone()))
                .is_ok();
        if !parses {
            match previous {
                Some(previous) => candidate.insert(key.clone(), previous),
                None => candidate.remove(key),
            };
            reset.push(key.clone());
        }
    }
    let config = serde_json::from_value(serde_json::Value::Object(candidate))?;
    // Keep the original before any save replaces the unreadable values.
    let backup = path.with_extension("json.unreadable");
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&backup)
    {
        Ok(file) => {
            let mut file = file;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if fs::read(&backup)? != bytes {
                bail!(
                    "{} already holds an older unreadable copy",
                    backup.display()
                )
            }
        }
        Err(error) => return Err(error.into()),
    }
    Ok(LoadedConfig {
        config,
        saved,
        reset,
    })
}

fn save_config(
    path: &Path,
    config: &UserConfig,
    saved: &serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
    // Older builds reject the whole file without this key. Keep it on disk
    // for downgrades, outside the preferences we read or let users change.
    #[derive(serde::Serialize)]
    struct SavedConfig<'a> {
        #[serde(flatten)]
        config: &'a UserConfig,
        automatic_delivery: bool,
    }
    let saved_config = SavedConfig {
        config,
        automatic_delivery: true,
    };
    let serde_json::Value::Object(mut output) = serde_json::to_value(&saved_config)? else {
        bail!("settings are not a JSON object")
    };
    // shortcut: only top-level unknown keys survive; nested ones in known
    // sections are dropped. Upgrade if a newer build adds nested settings.
    for (key, value) in saved {
        if !output.contains_key(key) {
            output.insert(key.clone(), value.clone());
        }
    }
    fs::create_dir_all(path.parent().context("config path has no parent")?)?;
    let temporary = path.with_extension("json.tmp");
    let mut file = fs::File::create(&temporary)?;
    file.write_all(&serde_json::to_vec_pretty(&output)?)?;
    crate::history::replace_file(file, &temporary, path)
}

fn save_snippet(recording: &mumbl_audio::Recording, id: u64) -> Result<PathBuf> {
    let directory = mumbl_platform::snippets_dir();
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&directory)
        .context("create audio snippets directory")?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let path = directory.join(format!(
        "snippet-{timestamp:020}-{}-{id}.wav",
        std::process::id()
    ));
    recording.save_wav(&path)?;
    Ok(path)
}

fn latest_snippet() -> Option<PathBuf> {
    fs::read_dir(mumbl_platform::snippets_dir())
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "wav")
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("snippet-"))
        })
        .max()
}
