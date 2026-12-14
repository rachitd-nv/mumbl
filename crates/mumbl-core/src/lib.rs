mod text;
use serde::{Deserialize, Serialize};
use std::time::Instant;
pub use text::{TextCleanupOptions, clean_text, clean_text_after, clean_text_with_options};
use thiserror::Error;

pub const MAX_RECORDING_SECONDS: u64 = 120;
pub const PARAKEET_MODEL: &str = "parakeet-unified-en-0.6b";
pub const DEFAULT_MODEL: &str = PARAKEET_MODEL;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    #[default]
    Idle,
    Recording,
    Finalizing,
    Transcribing,
    Transforming,
    Ready,
    DeliveryAttempted,
    Cancelled,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transcript {
    pub session_id: u64,
    pub raw: String,
    pub cleaned: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Replacement {
    pub from: String,
    pub to: String,
    /// Match whole words, ignoring case. Older configs matched substrings.
    #[serde(default)]
    pub whole_word: bool,
}

/// How dictated text is finished for a particular application.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AppStyle {
    /// Sentences with capitals and final punctuation.
    #[default]
    Prose,
    /// Like prose, without the final period, as is usual in chat.
    Chat,
    /// No automatic capitals or periods; commands and numbers still apply.
    Raw,
}

impl AppStyle {
    pub const ALL: [Self; 3] = [Self::Prose, Self::Chat, Self::Raw];

    pub fn label(self) -> &'static str {
        match self {
            Self::Prose => "Prose",
            Self::Chat => "Chat",
            Self::Raw => "Raw",
        }
    }

    pub fn options(self, base: &TextCleanupOptions) -> TextCleanupOptions {
        let mut options = base.clone();
        if self == Self::Raw {
            options.smart_punctuation = false;
        }
        options
    }

    pub fn finish(self, mut text: String) -> String {
        if self == Self::Chat && text.ends_with('.') && !text.ends_with("..") {
            text.pop();
        }
        text
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppProfile {
    /// Application name as shown in Settings, e.g. "Slack".
    pub app: String,
    pub style: AppStyle,
}

/// The style for the focused application; prose when unknown or unlisted.
pub fn style_for(profiles: &[AppProfile], app: Option<&str>) -> AppStyle {
    app.and_then(|app| {
        profiles
            .iter()
            .find(|profile| profile.app.trim().eq_ignore_ascii_case(app.trim()))
    })
    .map_or(AppStyle::Prose, |profile| profile.style)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserConfig {
    #[serde(default)]
    pub transforms: TransformConfig,
    pub microphone: Option<String>,
    pub model: String,
    /// Transcribe committed phrases while the recording is still in progress.
    #[serde(default = "default_true")]
    pub streaming: bool,
    /// Retain completed dictations as local WAV files for troubleshooting.
    #[serde(default)]
    pub save_audio_snippets: bool,
    #[serde(default)]
    pub replacements: Vec<Replacement>,
    /// Names and terms to bias recognition toward, spelled as they should appear.
    #[serde(default)]
    pub vocabulary: Vec<String>,
    /// Recognition language code; `None` detects it. English-only models ignore it.
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub app_profiles: Vec<AppProfile>,
    /// Opt-in: add the window title and highlighted text to recognition context.
    #[serde(default)]
    pub screen_context: bool,
    /// Opt in to saving transcript history so it survives restarts.
    #[serde(default)]
    pub keep_history: bool,
    #[serde(default)]
    pub text_cleanup: TextCleanupOptions,
    /// Set after the first successful dictation; Settings then collapses the
    /// tutorial by default.
    #[serde(default)]
    pub has_dictated: bool,
    /// A quick tap of the chord keeps recording until the next press, and
    /// Escape cancels.
    #[serde(default)]
    pub tap_to_toggle: bool,
}

fn default_true() -> bool {
    true
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            transforms: TransformConfig::default(),
            microphone: None,
            model: DEFAULT_MODEL.into(),
            streaming: true,
            save_audio_snippets: false,
            replacements: Vec::new(),
            vocabulary: Vec::new(),
            language: None,
            app_profiles: Vec::new(),
            screen_context: false,
            keep_history: false,
            text_cleanup: TextCleanupOptions::default(),
            has_dictated: false,
            tap_to_toggle: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransformMode {
    /// `rephrase` was a short-lived separate mode; read it as Polish.
    #[serde(alias = "rephrase")]
    Polish,
    #[default]
    PromptEngineer,
}

impl TransformMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Polish => "Polish",
            Self::PromptEngineer => "Prompt Engineer",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TransformConfig {
    pub enabled: bool,
    pub mode: TransformMode,
    pub auto_apply: bool,
    pub model: String,
    pub polish_prompt: String,
    pub engineer_prompt: String,
}

impl Default for TransformConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: TransformMode::default(),
            auto_apply: false,
            model: String::new(),
            polish_prompt: String::new(),
            engineer_prompt: String::new(),
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SessionError {
    #[error("a recording or transcription is already active")]
    Busy,
    #[error("there is no active recording")]
    NotRecording,
    #[error("event belongs to a stale session")]
    Stale,
    #[error("invalid state transition from {0:?} to {1:?}")]
    InvalidTransition(SessionPhase, SessionPhase),
}

#[derive(Debug)]
pub struct SessionMachine {
    id: u64,
    phase: SessionPhase,
    started_at: Option<Instant>,
    last: Option<Transcript>,
}

impl Default for SessionMachine {
    fn default() -> Self {
        Self {
            id: 0,
            phase: SessionPhase::Idle,
            started_at: None,
            last: None,
        }
    }
}

impl SessionMachine {
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn phase(&self) -> SessionPhase {
        self.phase
    }
    pub fn last(&self) -> Option<&Transcript> {
        self.last.as_ref()
    }

    /// Drop the copy-last source without cancelling an active recording.
    pub fn forget_transcript(&mut self) {
        self.last = None;
    }

    pub fn start(&mut self) -> Result<u64, SessionError> {
        if !matches!(
            self.phase,
            SessionPhase::Idle
                | SessionPhase::Cancelled
                | SessionPhase::Error
                | SessionPhase::DeliveryAttempted
                | SessionPhase::Ready
        ) {
            return Err(SessionError::Busy);
        }
        self.id = self.id.wrapping_add(1).max(1);
        self.phase = SessionPhase::Recording;
        self.started_at = Some(Instant::now());
        Ok(self.id)
    }

    pub fn transition(&mut self, id: u64, next: SessionPhase) -> Result<(), SessionError> {
        if id != self.id {
            return Err(SessionError::Stale);
        }
        let valid = matches!(
            (self.phase, next),
            (SessionPhase::Recording, SessionPhase::Finalizing)
                | (SessionPhase::Finalizing, SessionPhase::Transcribing)
                | (SessionPhase::Transcribing, SessionPhase::Transforming)
                | (SessionPhase::Transforming, SessionPhase::Ready)
                | (SessionPhase::Ready, SessionPhase::Transforming)
                | (SessionPhase::Ready, SessionPhase::DeliveryAttempted)
                | (SessionPhase::DeliveryAttempted, SessionPhase::Idle)
                | (SessionPhase::Ready, SessionPhase::Idle)
        );
        if !valid {
            return Err(SessionError::InvalidTransition(self.phase, next));
        }
        self.phase = next;
        Ok(())
    }

    pub fn finish(
        &mut self,
        id: u64,
        raw: String,
        replacements: &[Replacement],
        options: &TextCleanupOptions,
    ) -> Result<Transcript, SessionError> {
        self.finish_after(id, raw, replacements, options, None)
    }

    /// Like [`Self::finish`], for text inserted right after `previous`.
    pub fn finish_after(
        &mut self,
        id: u64,
        raw: String,
        replacements: &[Replacement],
        options: &TextCleanupOptions,
        previous: Option<&str>,
    ) -> Result<Transcript, SessionError> {
        self.transition(id, SessionPhase::Transforming)?;
        let transcript = Transcript {
            session_id: id,
            cleaned: clean_text_after(&raw, replacements, options, previous),
            raw,
        };
        self.last = Some(transcript.clone());
        self.transition(id, SessionPhase::Ready)?;
        Ok(transcript)
    }

    pub fn cancel(&mut self) -> u64 {
        self.id = self.id.wrapping_add(1).max(1);
        self.phase = SessionPhase::Cancelled;
        self.started_at = None;
        self.id
    }

    /// Commit model output only while this session is still transforming.
    pub fn finish_transform(&mut self, id: u64, text: String) -> Result<(), SessionError> {
        self.transition(id, SessionPhase::Ready)?;
        if let Some(last) = &mut self.last {
            last.cleaned = text;
        }
        Ok(())
    }

    pub fn fail(&mut self, id: u64) -> Result<(), SessionError> {
        if id != self.id {
            return Err(SessionError::Stale);
        }
        self.phase = SessionPhase::Error;
        Ok(())
    }

    /// Quietly ends a session that produced nothing usable (too short, silent)
    /// and returns to `Idle` without surfacing an error state.
    pub fn discard(&mut self, id: u64) -> Result<(), SessionError> {
        if id != self.id {
            return Err(SessionError::Stale);
        }
        self.phase = SessionPhase::Idle;
        self.started_at = None;
        Ok(())
    }

    /// Clears a displayed `Error` back to `Idle`. Returns whether anything changed.
    pub fn dismiss_error(&mut self) -> bool {
        if self.phase == SessionPhase::Error {
            self.phase = SessionPhase::Idle;
            true
        } else {
            false
        }
    }
}

/// Gap between two spoken pieces, in milliseconds, at or above which the
/// joined transcript may start a new paragraph. A pause alone is not enough:
/// the preceding piece must also end a sentence, otherwise a thinking pause in
/// the middle of a sentence would split it. Streaming commits chunks at pauses
/// of about 600 ms, so ordinary dictation pauses stay well below this.
pub const PARAGRAPH_GAP_MS: i64 = 2500;

/// True when `text` ends with sentence-final punctuation, allowing for a
/// trailing quote or bracket.
pub fn ends_sentence(text: &str) -> bool {
    text.trim_end()
        .chars()
        .rev()
        .find(|c| !matches!(c, '"' | '\'' | '”' | '’' | ')' | ']'))
        .is_some_and(|c| matches!(c, '.' | '!' | '?' | '…'))
}

/// A piece of recognised speech with its position in the recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpokenPiece {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

/// Joins pieces in order with single spaces. A paragraph break is inserted only
/// when the silence between two pieces reaches [`PARAGRAPH_GAP_MS`] *and* the
/// earlier piece ends a sentence. Internal whitespace is normalised so the
/// result never contains doubled spaces or stray newlines from the recogniser.
/// Empty pieces are skipped without affecting the gap computation.
pub fn join_pieces(pieces: &[SpokenPiece]) -> String {
    let mut text = String::new();
    let mut previous_end = None;
    for piece in pieces {
        let normalised = piece.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalised.is_empty() {
            continue;
        }
        if !text.is_empty() {
            let long_pause =
                previous_end.is_some_and(|end| piece.start_ms - end >= PARAGRAPH_GAP_MS);
            if long_pause && ends_sentence(&text) {
                text.push_str("\n\n");
            } else {
                text.push(' ');
            }
        }
        text.push_str(&normalised);
        previous_end = Some(piece.end_ms);
    }
    text
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum ControlCommand {
    Toggle,
    Start,
    Stop,
    Cancel,
    Show,
    Status,
    CopyLast,
    /// Apply the selected transform to the highlighted text in the focused window.
    TransformSelection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlResponse {
    pub ok: bool,
    pub message: String,
    pub phase: Option<SessionPhase>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transforms_preserve_raw_and_reject_cancelled_results() {
        let mut machine = SessionMachine::default();
        let id = machine.start().unwrap();
        machine.transition(id, SessionPhase::Finalizing).unwrap();
        machine.transition(id, SessionPhase::Transcribing).unwrap();
        machine
            .finish(
                id,
                "rough request".into(),
                &[],
                &TextCleanupOptions::default(),
            )
            .unwrap();
        machine.transition(id, SessionPhase::Transforming).unwrap();
        assert_eq!(machine.start(), Err(SessionError::Busy));
        machine
            .finish_transform(id, "Improved prompt".into())
            .unwrap();
        assert_eq!(machine.last().unwrap().raw, "rough request");
        assert_eq!(machine.last().unwrap().cleaned, "Improved prompt");
        machine.transition(id, SessionPhase::Transforming).unwrap();
        machine.cancel();
        assert_eq!(
            machine.finish_transform(id, "Late output".into()),
            Err(SessionError::Stale)
        );
        assert_eq!(machine.last().unwrap().cleaned, "Improved prompt");
        let config: UserConfig = serde_json::from_str(
            r#"{"microphone":null,"model":"tiny.en","automatic_delivery":false}"#,
        )
        .unwrap();
        assert!(!config.transforms.auto_apply);
        assert!(config.transforms.model.is_empty());
    }

    #[test]
    fn retired_rephrase_mode_loads_as_polish() {
        let config: TransformConfig =
            serde_json::from_str(r#"{"mode":"rephrase","rephrase_prompt":"x","model":"m"}"#)
                .unwrap();
        assert_eq!(config.mode, TransformMode::Polish);
        assert_eq!(config.model, "m");
    }

    #[test]
    fn transform_bypass_preserves_existing_preferences() {
        let mut config: TransformConfig =
            serde_json::from_str(r#"{"auto_apply":true,"mode":"polish","model":"local-model"}"#)
                .unwrap();
        assert!(config.enabled);
        config.enabled = false;
        let saved = serde_json::to_string(&config).unwrap();
        let restored: TransformConfig = serde_json::from_str(&saved).unwrap();
        assert!(!restored.enabled);
        assert!(restored.auto_apply);
        assert_eq!(restored.mode, TransformMode::Polish);
        assert_eq!(restored.model, "local-model");
    }

    #[test]
    fn cancellation_invalidates_late_results() {
        let mut machine = SessionMachine::default();
        let old = machine.start().unwrap();
        machine.cancel();
        assert_eq!(
            machine.transition(old, SessionPhase::Finalizing),
            Err(SessionError::Stale)
        );
    }

    #[test]
    fn app_styles_match_by_name_and_finish_text() {
        let profiles = vec![
            AppProfile {
                app: "Slack".into(),
                style: AppStyle::Chat,
            },
            AppProfile {
                app: "Gnome Terminal".into(),
                style: AppStyle::Raw,
            },
        ];
        assert_eq!(style_for(&profiles, Some("slack")), AppStyle::Chat);
        assert_eq!(style_for(&profiles, Some("Firefox")), AppStyle::Prose);
        assert_eq!(style_for(&profiles, None), AppStyle::Prose);
        assert_eq!(
            AppStyle::Chat.finish("See you soon.".into()),
            "See you soon"
        );
        assert_eq!(AppStyle::Chat.finish("Really?".into()), "Really?");
        assert_eq!(AppStyle::Chat.finish("Wait...".into()), "Wait...");
        let raw = AppStyle::Raw.options(&TextCleanupOptions::default());
        assert_eq!(
            clean_text_with_options("git status", &[], &raw),
            "git status"
        );
    }
    #[test]
    fn older_configs_load_with_new_defaults() {
        let config: UserConfig = serde_json::from_str(
            r#"{"microphone":null,"model":"base.en","automatic_delivery":true,
                "replacements":[{"from":"a","to":"b"}]}"#,
        )
        .unwrap();
        assert!(!config.replacements[0].whole_word);
        assert!(config.vocabulary.is_empty() && config.app_profiles.is_empty());
        assert!(config.language.is_none() && !config.screen_context);
        assert!(!config.keep_history);
        let opted_in: UserConfig = serde_json::from_str(
            r#"{"microphone":null,"model":"base.en","automatic_delivery":true,"keep_history":true}"#,
        )
        .unwrap();
        assert!(opted_in.keep_history);
    }
    #[test]
    fn cleanup_is_conservative_and_ordered() {
        let result = clean_text(
            "  do   not change  42 ",
            &[Replacement {
                whole_word: false,
                from: "42".into(),
                to: "forty-two".into(),
            }],
        );
        assert_eq!(result, "Do not change forty-two.");
    }

    #[test]
    fn cleanup_preserves_paragraphs_and_adds_sentence_form() {
        let result = clean_text("first thought\n\nsecond thought!", &[]);
        assert_eq!(result, "First thought.\n\nSecond thought!");
    }

    #[test]
    fn discard_returns_to_idle_and_error_can_be_dismissed() {
        let mut machine = SessionMachine::default();
        let id = machine.start().unwrap();
        machine.discard(id).unwrap();
        assert_eq!(machine.phase(), SessionPhase::Idle);
        let id = machine.start().unwrap();
        machine.fail(id).unwrap();
        assert!(machine.dismiss_error());
        assert_eq!(machine.phase(), SessionPhase::Idle);
        assert!(!machine.dismiss_error());
    }

    fn piece(start_ms: i64, end_ms: i64, text: &str) -> SpokenPiece {
        SpokenPiece {
            start_ms,
            end_ms,
            text: text.into(),
        }
    }

    #[test]
    fn pieces_join_with_single_spaces_and_normalised_whitespace() {
        let pieces = [
            piece(0, 900, "first"),
            piece(1100, 1800, "  "),
            piece(1300, 1900, "second\n  part"),
            piece(2100, 2500, " third "),
        ];
        assert_eq!(join_pieces(&pieces), "first second part third");
    }

    #[test]
    fn mid_sentence_pause_does_not_start_a_paragraph() {
        // A three second thinking pause without sentence punctuation before it.
        let pieces = [
            piece(0, 1000, "I want to schedule"),
            piece(4000, 5000, "the meeting for Friday."),
        ];
        assert_eq!(
            join_pieces(&pieces),
            "I want to schedule the meeting for Friday."
        );
    }

    #[test]
    fn long_pause_after_a_sentence_starts_a_paragraph() {
        let pieces = [
            piece(0, 1000, "That is the plan."),
            piece(4000, 5000, "Next topic."),
        ];
        assert_eq!(join_pieces(&pieces), "That is the plan.\n\nNext topic.");
        // A one second pause is an ordinary dictation pause, even after a sentence.
        let pieces = [
            piece(0, 1000, "That is the plan."),
            piece(2200, 3000, "Next topic."),
        ];
        assert_eq!(join_pieces(&pieces), "That is the plan. Next topic.");
    }

    #[test]
    fn sentence_end_detection_allows_closing_quotes() {
        assert!(ends_sentence("Done."));
        assert!(ends_sentence("He said \"done.\""));
        assert!(ends_sentence("Really?  "));
        assert!(!ends_sentence("and then"));
        assert!(!ends_sentence("wait,"));
    }

    #[test]
    fn cannot_start_twice() {
        let mut machine = SessionMachine::default();
        machine.start().unwrap();
        assert_eq!(machine.start(), Err(SessionError::Busy));
    }
}
