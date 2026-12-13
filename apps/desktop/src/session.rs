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
        atomic::{AtomicBool, AtomicU32, Ordering},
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
    /// Application focused at the most recent recording start, for Settings.
    pub(crate) last_app: Mutex<Option<String>>,
    /// The last text delivered, where, and when; a dictation into the same
    /// window soon after continues it.
    pub(crate) last_delivery: Mutex<Option<Delivered>>,
    /// Transcripts, oldest first.
    pub(crate) history: Mutex<Vec<crate::history::HistoryEntry>>,
    history_path: PathBuf,
    pub(crate) model_installing: AtomicBool,
    pub(crate) push_to_talk_ready: AtomicBool,
    /// A recording was started by holding the dash; the X11 input thread stops
    /// it when the left button is released anywhere on screen.
    pub(crate) mouse_release_pending: AtomicBool,
    /// X server time of the last click or plain keystroke, which clears or
    /// replaces a highlight; 0 when the X11 input thread is not running.
    pub(crate) last_deselect_input: AtomicU32,
    pub(crate) show_settings_requested: AtomicBool,
    /// The selected transform is rewriting highlighted text.
    pub(crate) selection_busy: AtomicBool,
    /// The last take ended without speech-level audio, so the overlay skips
    /// the Processing pill while the worker confirms there is nothing to paste.
    pub(crate) silent_take: AtomicBool,
    /// Outcome of the latest highlighted-text transform, shown on the overlay until `until`.
    pub(crate) selection_note: Mutex<Option<SelectionNote>>,
}

#[derive(Debug, Clone)]
pub(crate) struct SelectionNote {
    pub(crate) text: String,
    pub(crate) failed: bool,
    pub(crate) until: Instant,
}

impl Shared {
    pub(crate) fn new() -> Self {
        let config = load_config().unwrap_or_default();
        let history_path = mumbl_platform::history_path();
        let history = if config.keep_history {
            crate::history::load_from(&history_path)
        } else {
            Vec::new()
        };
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
            last_app: Mutex::new(None),
            last_delivery: Mutex::new(None),
            history: Mutex::new(history),
            history_path,
            model_installing: AtomicBool::new(false),
            push_to_talk_ready: AtomicBool::new(false),
            mouse_release_pending: AtomicBool::new(false),
            last_deselect_input: AtomicU32::new(0),
            show_settings_requested: AtomicBool::new(false),
            selection_busy: AtomicBool::new(false),
            silent_take: AtomicBool::new(false),
            selection_note: Mutex::new(None),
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
        let focus = mumbl_platform::focused_window();
        // A rejected start must not change the target of an in-flight result.
        let id = lock(&self.machine).start()?;
        if let Some(app) = focus.as_ref().and_then(|f| f.app_name.clone()) {
            *lock(&self.last_app) = Some(app);
        }
        *lock(&self.focus_target) = focus;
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
            config.language.clone()
        };
        // Read once, off the recording path, before the first chunk is sent.
        let screen_context = config
            .screen_context
            .then(|| self.screen_context())
            .flatten();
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
        self.silent_take
            .store(!recorder.heard_speech(), Ordering::SeqCst);
        let pump = lock(&self.pump).take();
        let id = lock(&self.machine).id();
        lock(&self.machine).transition(id, SessionPhase::Finalizing)?;
        self.set_status("Finalizing audio…");
        let shared = self.clone();
        thread::spawn(move || {
            // No duration check here: the overlay's auto-stop fires at the cap, so
            // the stopped length is always slightly over it (issue #7).
            let result = shared.finish_recording(id, recorder.stop(), pump);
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
        let (app, window, terminal) =
            lock(&self.focus_target)
                .as_ref()
                .map_or((None, None, false), |t| {
                    (
                        t.app_name.clone(),
                        Some(t.window_id.clone()),
                        mumbl_platform::is_terminal(Some(t)),
                    )
                });
        let style = mumbl_core::style_for(&config.app_profiles, app.as_deref());
        let previous = continuation(lock(&self.last_delivery).as_ref(), &window, terminal);
        let mut transcript = lock(&self.machine).finish_after(
            id,
            raw,
            &config.replacements,
            &style.options(&config.text_cleanup),
            previous.as_deref(),
        )?;
        transcript.cleaned = style.finish(transcript.cleaned);
        if transcript.cleaned.is_empty() {
            return Err(NoSpeechDetected.into());
        }
        if config.transforms.enabled
            && config.transforms.auto_apply
            && !transcript.cleaned.trim().is_empty()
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
                    lock(&self.machine).finish_transform(id, text.clone())?;
                    transcript.cleaned = text;
                }
                Err(error) => {
                    if lock(&self.machine).id() == id {
                        self.remember(&transcript, app, config.keep_history);
                    }
                    return Err(error);
                }
            }
        }
        self.remember(&transcript, app, config.keep_history);
        self.set_status("Transcript ready");
        let _delivery = lock(&self.delivery_gate);
        let is_current = || lock(&self.machine).id() == id;
        if !is_current() {
            bail!("session was cancelled");
        }
        if config.automatic_delivery {
            let target = lock(&self.focus_target).take();
            match mumbl_platform::deliver_text_to_checked(
                &transcript.cleaned,
                target.as_ref(),
                is_current,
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
                    self.mark_dictated();
                }
                mumbl_platform::DeliveryOutcome::ManualRequired => self.set_status(
                    "Automatic paste is unavailable here; the transcript is on the clipboard.",
                ),
                mumbl_platform::DeliveryOutcome::Cancelled => {}
            }
        } else {
            *lock(&self.focus_target) = None;
            mumbl_platform::copy_text(&transcript.cleaned)?;
            if !is_current() {
                bail!("session was cancelled");
            }
            self.set_status("Copied to the clipboard.");
            self.mark_dictated();
        }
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

    /// Add a transcript to memory and persist it only if history was enabled
    /// at both recording start and completion. Holding the history lock while
    /// checking the current setting serializes writes with Clear transcripts.
    pub(crate) fn remember(
        &self,
        transcript: &mumbl_core::Transcript,
        app: Option<String>,
        keep_at_start: bool,
    ) {
        let entry = crate::history::HistoryEntry {
            at: crate::history::now_ms(),
            text: transcript.cleaned.trim().to_owned(),
            raw: transcript.raw.trim().to_owned(),
            app,
        };
        let mut history = lock(&self.history);
        history.push(entry.clone());
        let trimmed = history.len() > crate::history::MAX_ENTRIES;
        if trimmed {
            let excess = history.len() - crate::history::MAX_ENTRIES;
            history.drain(..excess);
        }
        if keep_at_start && lock(&self.config).keep_history {
            // Trim from the file, not memory: memory also holds entries
            // dictated while history was off, which must never reach disk.
            let saved = if trimmed {
                crate::history::read_from(&self.history_path).and_then(|mut kept| {
                    kept.push(entry);
                    let excess = kept.len().saturating_sub(crate::history::MAX_ENTRIES);
                    kept.drain(..excess);
                    crate::history::rewrite_to(&self.history_path, &kept)
                })
            } else {
                crate::history::append_to(&self.history_path, &entry)
            };
            if let Err(error) = saved {
                self.set_error(format!("save transcripts: {error:#}"));
            }
        }
    }

    pub(crate) fn clear_history(&self) {
        let mut history = lock(&self.history);
        history.clear();
        if let Err(error) = crate::history::delete_at(&self.history_path) {
            self.set_error(format!("clear transcripts: {error:#}"));
        }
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
        let mut shared = Shared::new();
        shared.history_path = path;
        *lock(&shared.history) = Vec::new();
        *lock(&shared.config) = UserConfig::default();
        Arc::new(shared)
    }

    fn transcript(id: u64) -> mumbl_core::Transcript {
        mumbl_core::Transcript {
            session_id: id,
            raw: format!("raw {id}"),
            cleaned: format!("clean {id}"),
        }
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
    fn history_persists_only_when_enabled_at_start_and_completion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let shared = isolated_shared(path.clone());

        shared.remember(&transcript(1), None, false);
        assert!(!path.exists());
        lock(&shared.config).keep_history = true;
        shared.remember(&transcript(2), None, false);
        assert!(!path.exists());
        shared.remember(&transcript(3), None, true);
        assert_eq!(crate::history::load_from(&path).len(), 1);

        lock(&shared.config).keep_history = false;
        shared.clear_history();
        shared.remember(&transcript(4), None, true);
        assert!(!path.exists());
        assert_eq!(lock(&shared.history).len(), 1);
    }

    #[test]
    fn history_trim_never_saves_entries_remembered_while_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let shared = isolated_shared(path.clone());

        shared.remember(&transcript(1), None, false);
        shared.remember(&transcript(2), None, false);
        lock(&shared.config).keep_history = true;
        // 2 + 499 entries pushes memory one past the cap, forcing a trim.
        for id in 3..=crate::history::MAX_ENTRIES as u64 + 1 {
            shared.remember(&transcript(id), None, true);
        }
        let saved = crate::history::load_from(&path);
        assert_eq!(saved.len(), crate::history::MAX_ENTRIES - 1);
        assert_eq!(saved[0].text, "clean 3");
        assert!(
            saved
                .iter()
                .all(|entry| entry.text != "clean 1" && entry.text != "clean 2")
        );

        // Past the cap the file itself, not only what loads, holds 500 lines.
        shared.remember(&transcript(502), None, true);
        shared.remember(&transcript(503), None, true);
        let raw = fs::read_to_string(&path).unwrap();
        assert_eq!(raw.lines().count(), crate::history::MAX_ENTRIES);
        assert!(raw.lines().next().unwrap().contains("clean 4"));
    }

    #[test]
    fn clear_and_completed_dictation_leave_disk_and_memory_consistent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let shared = isolated_shared(path.clone());
        lock(&shared.config).keep_history = true;

        for id in 0..20 {
            shared.clear_history();
            let barrier = Arc::new(Barrier::new(3));
            let writer = {
                let shared = shared.clone();
                let barrier = barrier.clone();
                thread::spawn(move || {
                    barrier.wait();
                    shared.remember(&transcript(id), None, true);
                })
            };
            let clearer = {
                let shared = shared.clone();
                let barrier = barrier.clone();
                thread::spawn(move || {
                    barrier.wait();
                    shared.clear_history();
                })
            };
            barrier.wait();
            writer.join().unwrap();
            clearer.join().unwrap();
            assert_eq!(*lock(&shared.history), crate::history::load_from(&path));
        }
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

        let model = mumbl_asr::model_path(&UserConfig::default().model);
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
        *lock(&shared.worker) = Some(WorkerClient::spawn(&worker, &model).unwrap());
        let mut config = UserConfig::default();
        config.vocabulary.push("Kubernetes".into());
        let id = {
            let mut machine = lock(&shared.machine);
            let id = machine.start().unwrap();
            machine.transition(id, SessionPhase::Finalizing).unwrap();
            machine.transition(id, SessionPhase::Transcribing).unwrap();
            id
        };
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
        let pieces = shared.pump_chunks(id, receiver, audio, &config).unwrap();
        assert_eq!(pieces.len(), 2);
        let raw = mumbl_core::join_pieces(&pieces);
        assert_eq!(raw, "Hello. world.");
        let result = lock(&shared.machine)
            .finish(id, raw, &[], &config.text_cleanup)
            .unwrap();
        assert_eq!(result.cleaned, "Hello. World.");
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
        let raw_path = home.join("audio.raw");
        fs::write(&raw_path, vec![0_u8; 6400]).unwrap();
        let recording = mumbl_audio::Recording {
            raw_path,
            // What Recorder::stop reports after the overlay's auto-stop.
            duration: Duration::from_secs(mumbl_core::MAX_RECORDING_SECONDS)
                + Duration::from_millis(250),
            bytes: 6400,
        };
        let config = UserConfig {
            automatic_delivery: false,
            ..UserConfig::default()
        };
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
