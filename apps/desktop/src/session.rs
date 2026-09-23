//! Dictation session state shared between the UI, the control socket, and the
//! input threads: recording, chunked transcription, delivery, and config.

use anyhow::{Context, Result, bail};
use eframe::egui;
use mumbl_asr::{WorkerClient, WorkerRequest};
use mumbl_audio::{Chunk, Recorder, RecordingTooShort, SegmenterConfig};
use mumbl_core::{SessionMachine, SessionPhase, SpokenPiece, UserConfig};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    },
    thread,
    time::Duration,
};

/// Locks a mutex, recovering the data if another thread panicked while holding
/// it. A poisoned lock would otherwise take the whole app down on the next
/// access; every guarded value here is a plain snapshot that stays usable.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Background transcription of the chunks committed during one recording.
pub(crate) type ChunkPump = thread::JoinHandle<(Result<Vec<SpokenPiece>>, UserConfig)>;

pub(crate) struct Shared {
    /// Keeps start, stop and cancel from taking each other's recorder state.
    pub(crate) session_gate: Mutex<()>,
    pub(crate) machine: Mutex<SessionMachine>,
    pub(crate) recorder: Mutex<Option<Recorder>>,
    pub(crate) pump: Mutex<Option<ChunkPump>>,
    pub(crate) worker: Mutex<Option<WorkerClient>>,
    /// Serializes cancellation with the final clipboard and paste attempt.
    pub(crate) delivery_gate: Mutex<()>,
    pub(crate) last_snippet: Mutex<Option<(u64, PathBuf)>>,
    pub(crate) config: Mutex<UserConfig>,
    pub(crate) status: Mutex<String>,
    pub(crate) error: Mutex<Option<String>>,
    pub(crate) context: Mutex<Option<egui::Context>>,
    pub(crate) focus_target: Mutex<Option<mumbl_platform::FocusTarget>>,
    pub(crate) model_installing: AtomicBool,
    pub(crate) push_to_talk_ready: AtomicBool,
    /// A recording was started by holding the dash; the X11 input thread stops
    /// it when the left button is released anywhere on screen.
    pub(crate) mouse_release_pending: AtomicBool,
    pub(crate) show_settings_requested: AtomicBool,
}

impl Shared {
    pub(crate) fn new() -> Self {
        let config = load_config().unwrap_or_default();
        let initial_status = if mumbl_asr::model_path(&config.model).is_file() {
            "Ready for offline dictation."
        } else {
            "Ready. Install a model before first dictation."
        };
        Self {
            session_gate: Mutex::new(()),
            machine: Mutex::new(SessionMachine::default()),
            recorder: Mutex::new(None),
            pump: Mutex::new(None),
            worker: Mutex::new(None),
            delivery_gate: Mutex::new(()),
            last_snippet: Mutex::new(latest_snippet().map(|path| (0, path))),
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
    pub(crate) fn set_error(&self, value: impl Into<String>) {
        *lock(&self.error) = Some(value.into());
        self.repaint();
    }

    pub(crate) fn start_recording(self: &Arc<Self>) -> Result<()> {
        self.start_recording_with_id().map(|_| ())
    }

    pub(crate) fn start_recording_with_id(self: &Arc<Self>) -> Result<u64> {
        let _session = lock(&self.session_gate);
        *lock(&self.focus_target) = mumbl_platform::focused_window();
        let id = lock(&self.machine).start()?;
        let config = lock(&self.config).clone();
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
                    .spawn(move || {
                        let pieces = shared.pump_chunks(id, chunks, audio_path, &config);
                        (pieces, config)
                    })
                    .context("start chunk transcription")?;
                *lock(&self.pump) = Some(pump);
                *lock(&self.recorder) = Some(recorder);
                self.set_status(format!("Recording (session {id})…"));
                Ok(id)
            }
            Err(error) => {
                *lock(&self.focus_target) = None;
                let _ = lock(&self.machine).fail(id);
                Err(error)
            }
        }
    }

    /// Transcribes chunks as the segmenter commits them, in order, while the
    /// recording is still running. Returns once the channel closes, i.e. after
    /// the tail chunk that follows stop or cancel.
    pub(crate) fn pump_chunks(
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
            if lock(&self.machine).id() != id {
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
                clean_style_bias: config.text_cleanup.english
                    && config.text_cleanup.remove_fillers
                    && config.text_cleanup.experimental_prompt_bias,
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
    pub(crate) fn transcribe_with_worker(
        &self,
        model: &Path,
        request: &WorkerRequest,
    ) -> Result<String> {
        let mut worker_guard = lock(&self.worker);
        let worker = match worker_guard.as_mut() {
            Some(worker) => worker,
            None => worker_guard.insert(WorkerClient::spawn_preferred(model)?),
        };
        let is_current = || lock(&self.machine).id() == request.id;
        match worker.transcribe_checked(request, is_current) {
            Ok(text) => Ok(text),
            Err(first) => {
                *worker_guard = None;
                if !is_current() {
                    return Err(first);
                }
                let mut replacement = WorkerClient::spawn_preferred(model)?;
                let retry = replacement
                    .transcribe_checked(request, is_current)
                    .with_context(|| format!("inference retry after: {first:#}"))?;
                *worker_guard = Some(replacement);
                Ok(retry)
            }
        }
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
        let pump = lock(&self.pump).take();
        let id = lock(&self.machine).id();
        lock(&self.machine).transition(id, SessionPhase::Finalizing)?;
        self.set_status("Finalizing audio…");
        let shared = self.clone();
        thread::spawn(move || {
            let result = (|| -> Result<()> {
                let recording = recorder.stop()?;
                if recording.duration > Duration::from_secs(mumbl_core::MAX_RECORDING_SECONDS) {
                    bail!("recording exceeded the 120 second limit")
                }
                lock(&shared.machine).transition(id, SessionPhase::Transcribing)?;
                shared.set_status("Transcribing locally…");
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
                            let machine = lock(&shared.machine);
                            if machine.id() != id {
                                drop(machine);
                                let _ = fs::remove_file(&path);
                                bail!("session was cancelled")
                            }
                            *lock(&shared.last_snippet) = Some((id, path));
                        }
                        Err(error) => shared.set_error(format!(
                            "Could not save audio snippet: {error:#}. Transcription will continue."
                        )),
                    }
                }
                if lock(&shared.machine).id() != id {
                    bail!("session was cancelled")
                }
                let pieces = pieces?;
                // Keep the capture file alive until every chunk has been read.
                drop(recording);
                let raw = mumbl_core::join_pieces(&pieces);
                if raw.trim().is_empty() {
                    return Err(NoSpeechDetected.into());
                }
                let transcript = lock(&shared.machine).finish(
                    id,
                    raw,
                    &config.replacements,
                    &config.text_cleanup,
                )?;
                if transcript.cleaned.is_empty() {
                    return Err(NoSpeechDetected.into());
                }
                shared.set_status("Transcript ready");
                let _delivery = lock(&shared.delivery_gate);
                let is_current = || lock(&shared.machine).id() == id;
                if !is_current() {
                    bail!("session was cancelled");
                }
                if config.automatic_delivery {
                    let target = lock(&shared.focus_target).take();
                    match mumbl_platform::deliver_text_to_checked(
                        &transcript.cleaned,
                        target.as_ref(),
                        is_current,
                    )? {
                        mumbl_platform::DeliveryOutcome::Attempted => {
                            let mut machine = lock(&shared.machine);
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
                        mumbl_platform::DeliveryOutcome::Cancelled => {}
                    }
                } else {
                    *lock(&shared.focus_target) = None;
                    mumbl_platform::copy_text(&transcript.cleaned)?;
                    if !is_current() {
                        bail!("session was cancelled");
                    }
                    shared.set_status("Copied to the clipboard.");
                    shared.mark_dictated();
                }
                Ok(())
            })();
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
                    let _ = lock(&shared.machine).fail(id);
                    shared.set_error(format!("{error:#}"));
                    shared.set_status("Dictation failed; no text was inserted.");
                }
            }
        });
        Ok(())
    }

    /// Records the first successful dictation so Settings can stop leading
    /// with the tutorial.
    pub(crate) fn mark_dictated(&self) {
        let mut config = lock(&self.config);
        if !config.has_dictated {
            config.has_dictated = true;
            let _ = save_config(&config);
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
        // An already committed paste can finish, but none may start after
        // cancellation has returned to its caller.
        let _delivery = lock(&self.delivery_gate);
        *lock(&self.focus_target) = None;
        self.set_status("Cancelled. Late results will be ignored.");
    }

    pub(crate) fn copy_last(&self) -> Result<()> {
        let text = lock(&self.machine)
            .last()
            .map(|t| t.cleaned.clone())
            .context("there is no transcript to copy")?;
        mumbl_platform::copy_text(&text)?;
        self.set_status("Last transcript copied.");
        Ok(())
    }

    pub(crate) fn toggle(self: &Arc<Self>) -> Result<()> {
        let phase = lock(&self.machine).phase();
        if phase == SessionPhase::Recording {
            self.stop_recording()
        } else {
            self.start_recording()
        }
    }

    pub(crate) fn prewarm_worker(self: &Arc<Self>) {
        let shared = self.clone();
        thread::spawn(move || {
            let config = lock(&shared.config).clone();
            let model = mumbl_asr::model_path(&config.model);
            if !model.is_file() {
                return;
            }
            let worker = match WorkerClient::spawn_preferred(&model) {
                Ok(worker) => worker,
                Err(error) => {
                    shared.set_error(format!("Could not load model: {error:#}"));
                    shared.set_status("Model unavailable; open Models to repair it.");
                    return;
                }
            };
            let backend = worker.backend().to_owned();
            let mut current = lock(&shared.worker);
            if current.is_none() {
                *current = Some(worker);
                drop(current);
                shared.set_status(format!(
                    "Ready for offline dictation ({backend} inference)."
                ));
            }
        });
    }

    pub(crate) fn activate_model(self: &Arc<Self>, model: &str) -> Result<()> {
        if !mumbl_asr::model_path(model).is_file() {
            bail!("model '{model}' is not installed")
        }
        {
            let mut config = lock(&self.config);
            config.model = model.to_owned();
            save_config(&config)?;
        }
        *lock(&self.worker) = None;
        self.set_status(format!("Using {model}. Loading it for offline dictation…"));
        self.prewarm_worker();
        Ok(())
    }
}

/// Whisper returned an empty transcript; treated like a too-short recording.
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

pub(crate) fn load_config() -> Result<UserConfig> {
    let path = mumbl_platform::config_path();
    if !path.is_file() {
        return Ok(UserConfig::default());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub(crate) fn save_config(config: &UserConfig) -> Result<()> {
    let path = mumbl_platform::config_path();
    fs::create_dir_all(path.parent().context("config path has no parent")?)?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(config)?)?;
    fs::rename(temporary, path)?;
    Ok(())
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
