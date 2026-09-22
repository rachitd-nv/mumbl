use serde::{Deserialize, Serialize};
use std::time::Instant;
use thiserror::Error;

pub const MAX_RECORDING_SECONDS: u64 = 120;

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserConfig {
    pub microphone: Option<String>,
    pub model: String,
    pub automatic_delivery: bool,
    /// Transcribe committed phrases while the recording is still in progress.
    #[serde(default = "default_true")]
    pub streaming: bool,
    #[serde(default)]
    pub replacements: Vec<Replacement>,
    /// Set after the first successful dictation; Settings then collapses the
    /// tutorial by default.
    #[serde(default)]
    pub has_dictated: bool,
}

fn default_true() -> bool {
    true
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            microphone: None,
            model: "large-v3-turbo-q5_0".into(),
            automatic_delivery: true,
            streaming: true,
            replacements: Vec::new(),
            has_dictated: false,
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
    ) -> Result<Transcript, SessionError> {
        self.transition(id, SessionPhase::Transforming)?;
        let transcript = Transcript {
            session_id: id,
            cleaned: clean_text(&raw, replacements),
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

pub fn clean_text(input: &str, replacements: &[Replacement]) -> String {
    let mut output = input
        .split("\n\n")
        .map(|paragraph| paragraph.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|paragraph| !paragraph.is_empty())
        .map(format_sentence)
        .collect::<Vec<_>>()
        .join("\n\n");
    for replacement in replacements {
        if !replacement.from.is_empty() {
            output = output.replace(&replacement.from, &replacement.to);
        }
    }
    output.trim().to_string()
}

fn format_sentence(mut text: String) -> String {
    if let Some((index, first)) = text
        .char_indices()
        .find(|(_, character)| character.is_alphabetic())
    {
        let uppercase = first.to_uppercase().to_string();
        text.replace_range(index..index + first.len_utf8(), &uppercase);
    }
    if text
        .chars()
        .next_back()
        .is_some_and(|character| character.is_alphanumeric())
    {
        text.push('.');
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
    fn cleanup_is_conservative_and_ordered() {
        let result = clean_text(
            "  do   not change  42 ",
            &[Replacement {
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
