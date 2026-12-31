pub mod hotkey;
mod text;
pub use hotkey::Hotkey;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Instant;
pub use text::{
    TextCleanupOptions, clean_text, clean_text_after, clean_text_after_with_clipboard,
    clean_text_with_options, has_clipboard_splice_trigger,
};
use thiserror::Error;

pub const MAX_RECORDING_SECONDS: u64 = 1800;
pub const PARAKEET_MODEL: &str = "parakeet-unified-en-0.6b";
pub const DEFAULT_MODEL: &str = PARAKEET_MODEL;
pub const DEFAULT_TRANSFORM_TIMEOUT_SECS: u64 = 90;
pub const MIN_TRANSFORM_TIMEOUT_SECS: u64 = 5;
pub const MAX_TRANSFORM_TIMEOUT_SECS: u64 = 300;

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
    /// Dictated raw: `cleaned` is the words as heard.
    #[serde(default)]
    pub raw_take: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replacement {
    pub from: String,
    pub to: String,
    /// Match whole words, ignoring case. Older configs matched substrings.
    #[serde(default)]
    pub whole_word: bool,
}

/// Where the overlay's recording indicator sits on the active monitor.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IndicatorPosition {
    #[default]
    Bottom,
    Top,
}

impl IndicatorPosition {
    pub const ALL: [Self; 2] = [Self::Bottom, Self::Top];

    pub fn label(self) -> &'static str {
        match self {
            Self::Bottom => "Bottom",
            Self::Top => "Top",
        }
    }
}

/// How the hold-to-talk chord starts and ends a recording.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutMode {
    /// Hold to talk; release to finish.
    #[default]
    Hold,
    /// Hold to talk, or tap once to keep recording until the next press.
    Tap,
    /// Hold to talk, or double-tap to keep recording until the next press.
    HoldOrDoubleTap,
    /// Double-tap to start; press once to finish.
    DoubleTapOnly,
}

impl ShortcutMode {
    pub const ALL: [Self; 4] = [
        Self::Hold,
        Self::Tap,
        Self::HoldOrDoubleTap,
        Self::DoubleTapOnly,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Hold => "Hold",
            Self::Tap => "Hold or tap",
            Self::HoldOrDoubleTap => "Hold or double-tap",
            Self::DoubleTapOnly => "Double-tap",
        }
    }

    /// A take can keep recording with hands off the chord, so the cancel shortcut works.
    pub fn hands_free(self) -> bool {
        self != Self::Hold
    }
}

/// Which inference worker runs speech recognition.
/// `MUMBL_ASR_BACKEND`, when set, overrides it.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComputeDevice {
    /// The GPU worker when an NVIDIA GPU is present, otherwise the CPU.
    #[default]
    Auto,
    Gpu,
    Cpu,
}

impl ComputeDevice {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Gpu, Self::Cpu];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::Gpu => "GPU",
            Self::Cpu => "CPU",
        }
    }

    /// The matching `MUMBL_ASR_BACKEND` value.
    pub fn backend(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
        }
    }
}

/// A vocabulary term, spelled as it should appear, and misheard spellings
/// that are replaced with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VocabularyEntry {
    pub term: String,
    pub sounds_like: Vec<String>,
}

/// Lines such as `NeMo = nemo, neemo`, for display.
pub fn vocabulary_text(vocabulary: &[VocabularyEntry]) -> String {
    vocabulary
        .iter()
        .map(|v| match v.sounds_like.as_slice() {
            [] => v.term.clone(),
            aliases => format!("{} = {}", v.term, aliases.join(", ")),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One row per term: the term, then its misheard spellings, e.g.
/// `NeMo,nemo,neemo`. Cells with commas, quotes or edge spaces are quoted.
pub fn vocabulary_csv(vocabulary: &[VocabularyEntry]) -> String {
    let cell = |c: &String| {
        if c.contains([',', '"']) || c.trim() != c {
            format!("\"{}\"", c.replace('"', "\"\""))
        } else {
            c.clone()
        }
    };
    vocabulary
        .iter()
        .map(|v| {
            std::iter::once(&v.term)
                .chain(&v.sounds_like)
                .map(cell)
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Reads rows written by [`vocabulary_csv`] or a spreadsheet, one term per
/// line. Spaces around cells, blank rows, empty cells and rows with an empty
/// first cell are skipped. Tabs, other control characters and quoted line
/// breaks are kept so the caller can reject them.
pub fn parse_vocabulary_csv(csv: &str) -> Vec<VocabularyEntry> {
    csv.trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|row| {
            let mut cells = vec![String::new()];
            let mut quoted = false;
            let mut chars = row.chars().peekable();
            while let Some(c) = chars.next() {
                let cell = cells.last_mut().expect("starts with one cell");
                match c {
                    '"' if quoted && chars.peek() == Some(&'"') => {
                        chars.next();
                        cell.push('"');
                    }
                    '"' => quoted = !quoted,
                    ',' if !quoted => cells.push(String::new()),
                    c => cell.push(c),
                }
            }
            if quoted {
                // A quoted cell that spans lines; the line break makes the caller reject it.
                cells.last_mut().expect("starts with one cell").push('\n');
            }
            let mut cells = cells.into_iter().map(|c| c.trim_matches(' ').to_owned());
            let term = cells.next().filter(|t| !t.is_empty())?;
            Some(VocabularyEntry {
                term,
                sounds_like: cells.filter(|c| !c.is_empty()).collect(),
            })
        })
        .collect()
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
        if self == Self::Chat
            && (text.ends_with('.') && !text.ends_with("..")
                || text.ends_with('。') && !text.ends_with("。。"))
        {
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
    /// Opt-in: show the latest committed phrases above the recording pill.
    /// Needs `streaming`.
    #[serde(default)]
    pub live_text: bool,
    /// Retain completed dictations as local WAV files for troubleshooting.
    #[serde(default)]
    pub save_audio_snippets: bool,
    #[serde(default)]
    pub replacements: Vec<Replacement>,
    /// Names and terms to bias recognition toward, spelled as they should appear.
    #[serde(default)]
    pub vocabulary: Vec<String>,
    /// Misheard spellings of vocabulary terms, keyed by the term. Kept apart
    /// from `vocabulary` so older builds still load the file.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vocabulary_sounds_like: BTreeMap<String, Vec<String>>,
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
    /// How long saved transcripts are kept when `keep_history` is on.
    #[serde(default)]
    pub history_keep_for: HistoryKeepFor,
    #[serde(default)]
    pub text_cleanup: TextCleanupOptions,
    /// Set after the first successful dictation; Settings then collapses the
    /// tutorial by default.
    #[serde(default)]
    pub has_dictated: bool,
    /// Set when the first-run setup is finished or skipped, so it opens only once.
    #[serde(default)]
    pub setup_done: bool,
    /// The pre-[`ShortcutMode`] setting: true meant [`ShortcutMode::Tap`].
    /// Still written, so an older Mumbl keeps tap-to-toggle.
    #[serde(default)]
    pub tap_to_toggle: bool,
    /// Read through [`UserConfig::shortcut_mode`]; `None` in older configs.
    /// Always written, so a save replaces a value this build can't read.
    #[serde(default)]
    pub shortcut_mode: Option<ShortcutMode>,
    /// The cancel shortcut also works in Hold mode, where it otherwise does nothing.
    #[serde(default)]
    pub cancel_any_mode: bool,
    #[serde(default)]
    pub dictation_hotkey: Hotkey,
    /// Starts a take that skips cleanup, replacements and Transforms.
    #[serde(default)]
    pub raw_dictation_hotkey: Option<Hotkey>,
    #[serde(default = "default_cancel_hotkey")]
    pub cancel_hotkey: Hotkey,
    /// Optional short signature appended to dictated text (never in terminals).
    #[serde(default)]
    pub dictation_signature: String,
    #[serde(default)]
    pub indicator_position: IndicatorPosition,
    /// Set only by [`UserConfig::raw`] for one take; never saved.
    #[serde(skip)]
    pub raw_take: bool,
    #[serde(default)]
    pub compute_device: ComputeDevice,
    /// Free the loaded speech model after this many idle minutes; `None` keeps it loaded.
    #[serde(default)]
    pub unload_idle_minutes: Option<u32>,
    /// Leave dictated text on the clipboard after an automatic paste instead
    /// of restoring what the user had copied.
    #[serde(default)]
    pub keep_on_clipboard: bool,
    /// Short tones when recording starts, stops, is cancelled or fails.
    #[serde(default)]
    pub sound_effects: bool,
    /// Linear cue volume from 0.0 (silent) to 1.0.
    #[serde(default = "default_sound_volume")]
    pub sound_effect_volume: f32,
    #[serde(default)]
    pub sound_theme: SoundTheme,
    /// With the system default microphone, record from a wired or built-in
    /// one when the default is a Bluetooth headset.
    #[serde(default = "default_true")]
    pub avoid_bluetooth_microphone: bool,
    /// What happens to other sound (music, videos, calls) while recording.
    #[serde(default)]
    pub recording_playback: RecordingPlayback,
    /// Lower sets the output to this fraction of its volume, 0.0 to 1.0.
    #[serde(default = "default_duck_volume")]
    pub recording_duck_volume: f32,
    /// Leave the sound alone when it plays through headphones, which the
    /// microphone can't hear.
    #[serde(default)]
    pub speakers_only: bool,
}

fn default_cancel_hotkey() -> Hotkey {
    Hotkey::ESCAPE
}

fn default_sound_volume() -> f32 {
    0.5
}

fn default_duck_volume() -> f32 {
    0.2
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SoundTheme {
    /// Two-note chimes.
    #[default]
    Classic,
    /// Lower, gentler chimes.
    Soft,
    /// Brief clicks.
    Click,
}

impl SoundTheme {
    pub const ALL: [Self; 3] = [Self::Classic, Self::Soft, Self::Click];

    pub fn label(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::Soft => "Soft",
            Self::Click => "Click",
        }
    }
}

/// How long History keeps a saved transcript.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HistoryKeepFor {
    Day,
    Week,
    Month,
    #[default]
    Forever,
}

impl HistoryKeepFor {
    pub const ALL: [Self; 4] = [Self::Day, Self::Week, Self::Month, Self::Forever];

    pub fn label(self) -> &'static str {
        match self {
            Self::Day => "1 day",
            Self::Week => "1 week",
            Self::Month => "30 days",
            Self::Forever => "Forever",
        }
    }

    /// Oldest age in milliseconds a transcript may reach, or `None` to keep it.
    pub fn max_age_ms(self) -> Option<i64> {
        const DAY: i64 = 24 * 60 * 60 * 1000;
        match self {
            Self::Day => Some(DAY),
            Self::Week => Some(7 * DAY),
            Self::Month => Some(30 * DAY),
            Self::Forever => None,
        }
    }
}

fn setting_pointer(key: &str) -> String {
    key.split('.').fold(String::new(), |pointer, part| {
        format!("{pointer}/{}", part.replace('~', "~0").replace('/', "~1"))
    })
}

/// What Mumbl does to other sound while a take records.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecordingPlayback {
    #[default]
    Unchanged,
    Mute,
    /// Lower to [`UserConfig::recording_duck_volume`] of the current volume.
    Lower,
    /// Pause playing media players (MPRIS) and resume the ones Mumbl paused.
    Pause,
}

impl RecordingPlayback {
    pub const ALL: [Self; 4] = [Self::Unchanged, Self::Mute, Self::Lower, Self::Pause];

    pub fn label(self) -> &'static str {
        match self {
            Self::Unchanged => "Leave as is",
            Self::Mute => "Mute",
            Self::Lower => "Lower",
            Self::Pause => "Pause media",
        }
    }
}

fn default_true() -> bool {
    true
}

impl UserConfig {
    /// One setting as JSON, by its config key; `a.b` reaches a nested one.
    /// Only groups are entered, never a list's items.
    pub fn setting(&self, key: &str) -> Option<serde_json::Value> {
        let all = serde_json::to_value(self).ok()?;
        key.split('.')
            .try_fold(&all, |node, part| node.as_object()?.get(part))
            .cloned()
    }

    /// This configuration with one setting changed. `value` is JSON, or else
    /// taken as a string. Lists and groups have their own commands, so only
    /// single values change here.
    pub fn with_setting(&self, key: &str, value: &str) -> Result<Self, String> {
        let current = self
            .setting(key)
            .ok_or_else(|| format!("Unknown setting {key}. mumblctl settings list shows them."))?;
        if current.is_array() || current.is_object() {
            return Err(format!(
                "{key} holds several values. Change it in Settings or with its own mumblctl command."
            ));
        }
        let pointer = setting_pointer(key);
        let with = |value: serde_json::Value| -> Result<Self, serde_json::Error> {
            let given_null = value.is_null();
            let mut all = serde_json::to_value(self)?;
            if let Some(slot) = all.pointer_mut(&pointer) {
                *slot = value;
            }
            let next: Self = serde_json::from_value(all)?;
            // A number too large for its type would be saved as null and break loading.
            match next.setting(key) {
                Some(serde_json::Value::Null) if !given_null => {
                    Err(serde::de::Error::custom("out of range"))
                }
                _ => Ok(next),
            }
        };
        let text = serde_json::Value::String(value.to_owned());
        let changed = match serde_json::from_str::<serde_json::Value>(value) {
            // `123` or `true` for a text setting means that text.
            // A shortcut's own message says more than "expected a string".
            Ok(json) => {
                let shortcut = key.ends_with("_hotkey") && !json.is_string();
                with(json).or_else(|error| {
                    with(text).map_err(|unknown| if shortcut { unknown } else { error })
                })
            }
            Err(_) => with(text),
        };
        changed.map_err(|e| format!("Invalid value for {key}: {e}"))
    }

    /// The chosen shortcut mode, falling back to the older tap-to-toggle switch.
    pub fn shortcut_mode(&self) -> ShortcutMode {
        self.shortcut_mode.unwrap_or(if self.tap_to_toggle {
            ShortcutMode::Tap
        } else {
            ShortcutMode::Hold
        })
    }

    pub fn set_shortcut_mode(&mut self, mode: ShortcutMode) {
        self.shortcut_mode = Some(mode);
        self.tap_to_toggle = mode == ShortcutMode::Tap;
    }

    /// This configuration for one raw take: recognition settings stay, while
    /// cleanup, app styles, phrase replacements, Transforms and the signature are off.
    pub fn raw(mut self) -> Self {
        // `english` gates every word rule; without smart punctuation the
        // recognised text is only joined and spaced.
        self.text_cleanup.english = false;
        self.text_cleanup.smart_punctuation = false;
        self.text_cleanup.spoken_clipboard_splice = false;
        self.replacements.clear();
        // Chat style would drop a final period the model wrote.
        self.app_profiles.clear();
        self.transforms.enabled = false;
        self.dictation_signature.clear();
        self.raw_take = true;
        self
    }

    /// The vocabulary with each term's misheard spellings.
    pub fn vocabulary_entries(&self) -> Vec<VocabularyEntry> {
        self.vocabulary
            .iter()
            .map(|term| VocabularyEntry {
                term: term.clone(),
                sounds_like: self
                    .vocabulary_sounds_like
                    .get(term)
                    .cloned()
                    .unwrap_or_default(),
            })
            .collect()
    }

    /// One whole-word replacement per misheard spelling, in vocabulary order.
    /// shortcut: each runs on the previous one's output, like phrase
    /// replacements, so "Claude = cloud" also hits a "Cloud Run" written by an
    /// earlier spelling; switch to one longest-match pass if users report it.
    pub fn sounds_like_replacements(&self) -> Vec<Replacement> {
        self.vocabulary_entries()
            .into_iter()
            .flat_map(|v| {
                v.sounds_like.into_iter().map(move |from| Replacement {
                    from,
                    to: v.term.clone(),
                    whole_word: true,
                })
            })
            .collect()
    }

    /// Adds `term`, or merges `sounds_like` into the term already spelled
    /// that way, ignoring case and duplicates. True when the term is new.
    pub fn add_vocabulary(&mut self, term: &str, sounds_like: &[String]) -> bool {
        let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
        let term = term.trim();
        let existing = self.vocabulary.iter().find(|v| same(v, term)).cloned();
        let added = existing.is_none();
        let term = existing.unwrap_or_else(|| {
            self.vocabulary.push(term.to_owned());
            term.to_owned()
        });
        for alias in sounds_like
            .iter()
            .map(|a| a.trim())
            .filter(|a| !a.is_empty())
        {
            let aliases = self.vocabulary_sounds_like.entry(term.clone()).or_default();
            if !aliases.iter().any(|s| same(s, alias)) {
                aliases.push(alias.to_owned());
            }
        }
        added
    }

    /// Removes `term` and its spellings, ignoring case; false when absent.
    pub fn remove_vocabulary(&mut self, term: &str) -> bool {
        let term = term.trim().to_lowercase();
        let before = self.vocabulary.len();
        self.vocabulary.retain(|v| v.to_lowercase() != term);
        self.vocabulary_sounds_like
            .retain(|v, _| v.to_lowercase() != term);
        self.vocabulary.len() != before
    }
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            transforms: TransformConfig::default(),
            microphone: None,
            model: DEFAULT_MODEL.into(),
            streaming: true,
            live_text: false,
            save_audio_snippets: false,
            replacements: Vec::new(),
            vocabulary: Vec::new(),
            vocabulary_sounds_like: BTreeMap::new(),
            language: None,
            app_profiles: Vec::new(),
            screen_context: false,
            keep_history: false,
            history_keep_for: HistoryKeepFor::default(),
            text_cleanup: TextCleanupOptions::default(),
            has_dictated: false,
            setup_done: false,
            tap_to_toggle: false,
            shortcut_mode: None,
            cancel_any_mode: false,
            dictation_hotkey: Hotkey::default(),
            raw_dictation_hotkey: None,
            cancel_hotkey: default_cancel_hotkey(),
            dictation_signature: String::new(),
            sound_effects: false,
            avoid_bluetooth_microphone: true,
            recording_playback: RecordingPlayback::default(),
            recording_duck_volume: default_duck_volume(),
            speakers_only: false,
            sound_effect_volume: default_sound_volume(),
            sound_theme: SoundTheme::default(),
            indicator_position: IndicatorPosition::Bottom,
            raw_take: false,
            compute_device: ComputeDevice::Auto,
            unload_idle_minutes: None,
            keep_on_clipboard: false,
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
    /// Maximum seconds to wait for a local Ollama transform response.
    pub timeout_secs: u64,
    /// Opt-in: detect inline "rewrite this <instruction>" voice prompts during dictation.
    pub voice_prompt: bool,
}

impl TransformConfig {
    pub fn clamped_timeout_secs(&self) -> u64 {
        self.timeout_secs
            .clamp(MIN_TRANSFORM_TIMEOUT_SECS, MAX_TRANSFORM_TIMEOUT_SECS)
    }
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
            timeout_secs: DEFAULT_TRANSFORM_TIMEOUT_SECS,
            voice_prompt: false,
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
}

impl Default for SessionMachine {
    fn default() -> Self {
        Self {
            id: 0,
            phase: SessionPhase::Idle,
            started_at: None,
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
        self.finish_after_with_clipboard(id, raw, replacements, options, previous, None)
    }

    /// Like [`Self::finish_after`], supplying optional clipboard text for spoken clipboard splice.
    pub fn finish_after_with_clipboard(
        &mut self,
        id: u64,
        raw: String,
        replacements: &[Replacement],
        options: &TextCleanupOptions,
        previous: Option<&str>,
        clipboard: Option<&str>,
    ) -> Result<Transcript, SessionError> {
        self.transition(id, SessionPhase::Transforming)?;
        let transcript = Transcript {
            session_id: id,
            cleaned: clean_text_after_with_clipboard(
                &raw,
                replacements,
                options,
                previous,
                clipboard,
            ),
            raw,
            raw_take: false,
        };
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
    pub fn finish_transform(&mut self, id: u64) -> Result<(), SessionError> {
        self.transition(id, SessionPhase::Ready)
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
        .find(|c| {
            !matches!(
                c,
                '"' | '\'' | '”' | '’' | ')' | ']' | '」' | '』' | '）' | '】' | '》'
            )
        })
        .is_some_and(|c| matches!(c, '.' | '!' | '?' | '…' | '。' | '！' | '？' | '｡'))
}

// Use the text itself: a chunk can switch languages even within one recording.
fn is_cjk(c: char) -> bool {
    matches!(c,
        '\u{3001}'..='\u{303f}'  // CJK punctuation and iteration marks
        | '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' // kana
        | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' // Han
        | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{2fa1f}' | '\u{30000}'..='\u{323af}'
        | '\u{ff61}'..='\u{ff9f}' // halfwidth kana and punctuation
        | '，' | '！' | '？' | '：' | '；' | '（' | '）'
    )
}

/// Whether to add a space between speech fragments. Never remove spaces
/// already present in the recogniser's text.
pub fn needs_word_space(left: &str, right: &str) -> bool {
    // Quotes are shared by languages with different spacing conventions.
    !left.is_empty()
        && !right.is_empty()
        && !left.ends_with(char::is_whitespace)
        && !right.starts_with(char::is_whitespace)
        && !left
            .trim_end_matches(['”', '’', '"', '\''])
            .ends_with(is_cjk)
        && !right
            .trim_start_matches(['“', '‘', '"', '\''])
            .starts_with(is_cjk)
}

/// A piece of recognised speech with its position in the recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpokenPiece {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

/// Joins pieces in order, omitting spaces at Chinese and Japanese boundaries.
/// A paragraph break requires both a pause of at least [`PARAGRAPH_GAP_MS`]
/// and a sentence ending. Internal whitespace is normalised so the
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
            } else if needs_word_space(&text, &normalised) {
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
    /// Like `Toggle` and `Start`, for one take without cleanup, phrase
    /// replacements, Transforms or the signature.
    ToggleRaw,
    StartRaw,
    Stop,
    Cancel,
    Show,
    /// Open Settings on the first-run setup, for a replay.
    Setup,
    Status,
    CopyLast,
    /// Paste the last delivered transcript into the focused window.
    PasteLast,
    /// Apply the selected transform to the highlighted text in the focused window.
    TransformSelection,
    /// Run the focused app's full output pipeline on the entire focused text field.
    TransformField,
    /// List the vocabulary, one entry per line.
    VocabularyList,
    /// Add a term, or merge misheard spellings into the existing one.
    VocabularyAdd {
        term: String,
        #[serde(default)]
        sounds_like: Vec<String>,
    },
    VocabularyRemove {
        term: String,
    },
    /// The vocabulary as CSV, one term and its spellings per row.
    VocabularyExport,
    /// Merge CSV rows into the vocabulary, as `VocabularyAdd` does for each.
    VocabularyImport {
        csv: String,
    },
    /// The speech models, whether each is installed, and which is in use.
    ModelList {
        #[serde(default)]
        json: bool,
    },
    /// Switch to an installed speech model.
    ModelUse {
        name: String,
    },
    /// Delete an installed speech model that is not in use.
    ModelRemove {
        name: String,
    },
    /// Every setting and its value.
    SettingsList {
        #[serde(default)]
        json: bool,
    },
    /// One setting's value as JSON.
    SettingsGet {
        key: String,
    },
    /// Change one setting; `value` is JSON, or else a string.
    SettingsSet {
        key: String,
        value: String,
    },
}

/// An inline spoken voice prompt extracted from a dictation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoicePrompt {
    pub instruction: String,
    pub body: String,
}

/// Result of checking a dictation for an inline "rewrite this <instruction>" prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoicePromptMatch {
    None,
    /// Escaped with "literal rewrite this"; holds the text with "literal " removed.
    Escaped(String),
    Prompt(VoicePrompt),
}

/// Appends an optional dictation signature to finished prose while skipping
/// terminals, empty outputs, and command-only/punctuation-only dictations.
pub fn apply_dictation_signature(text: &str, signature: &str, terminal: bool) -> String {
    let sig = signature.trim();
    if terminal
        || sig.is_empty()
        || text.trim().is_empty()
        || !text.chars().any(char::is_alphanumeric)
    {
        return text.to_owned();
    }
    let body_end = text.trim_end_matches(['\n', '\r']).len();
    let (body, trailing_breaks) = text.split_at(body_end);
    let body_trimmed = body.trim_end();
    if body_trimmed.ends_with(sig) {
        return text.to_owned();
    }
    format!("{body_trimmed} {sig}{trailing_breaks}")
}

/// Extracts an inline spoken voice prompt ("rewrite this <instruction>") from
/// either the start or end of a cleaned dictation, preserving literal escapes
/// ("literal rewrite this") and refusing single-sentence false positives.
pub fn extract_voice_prompt(text: &str) -> VoicePromptMatch {
    if let Some(unescaped) = strip_literal_rewrite_escape(text) {
        return VoicePromptMatch::Escaped(unescaped);
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return VoicePromptMatch::None;
    }
    if let Some(prompt) = extract_prefix_voice_prompt(trimmed) {
        return VoicePromptMatch::Prompt(prompt);
    }
    if let Some(prompt) = extract_suffix_voice_prompt(trimmed) {
        return VoicePromptMatch::Prompt(prompt);
    }
    VoicePromptMatch::None
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '\'' || c == '’'
}

fn strip_literal_rewrite_escape(text: &str) -> Option<String> {
    let phrase = "literal rewrite this";
    let lower = text.to_ascii_lowercase();
    let mut in_quote: Option<char> = None;
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        let ch = rest.chars().next()?;
        if let Some(close) = in_quote {
            if ch == close {
                in_quote = None;
            }
            index += ch.len_utf8();
            continue;
        }
        if let Some(close) = match ch {
            '"' => Some('"'),
            '“' => Some('”'),
            _ => None,
        } {
            in_quote = Some(close);
            index += ch.len_utf8();
            continue;
        }
        if lower[index..].starts_with(phrase) {
            let before_ok = text[..index]
                .chars()
                .next_back()
                .is_none_or(|c| !is_word_char(c));
            let after_idx = index + phrase.len();
            let after_ok = text[after_idx..]
                .chars()
                .next()
                .is_none_or(|c| !is_word_char(c));
            if before_ok && after_ok {
                let literal_len = "literal ".len();
                let mut rebuilt = String::with_capacity(text.len() - literal_len);
                rebuilt.push_str(&text[..index]);
                let after = &text[index + literal_len..];
                if ch.is_uppercase() {
                    let mut chars = after.chars();
                    if let Some(first) = chars.next() {
                        rebuilt.extend(first.to_uppercase());
                        rebuilt.push_str(chars.as_str());
                    }
                } else {
                    rebuilt.push_str(after);
                }
                return Some(rebuilt);
            }
        }
        index += ch.len_utf8();
    }
    None
}

fn match_rewrite_this_prefix(s: &str) -> Option<&str> {
    let trigger = "rewrite this";
    if s.len() < trigger.len() || !s.is_char_boundary(trigger.len()) {
        return None;
    }
    if !s[..trigger.len()].eq_ignore_ascii_case(trigger) {
        return None;
    }
    let rest = &s[trigger.len()..];
    if rest.chars().next().is_some_and(is_word_char) {
        return None;
    }
    Some(rest)
}

fn clean_instruction(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_start_matches([',', ':', '-', '—', ';'])
        .trim()
        .trim_end_matches(['.', '!', '?', ',', ':', ';', '-', '—'])
        .trim();
    if cleaned.is_empty() || !cleaned.chars().any(char::is_alphanumeric) {
        return None;
    }
    Some(cleaned.to_owned())
}

fn ends_with_abbreviation(prefix: &str) -> bool {
    let word = prefix
        .rsplit(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    word.chars().count() == 1
        || matches!(
            word.as_str(),
            "mr" | "mrs" | "ms" | "dr" | "prof" | "sr" | "jr" | "st" | "vs" | "etc" | "eg" | "ie"
        )
}

fn has_substantive_text(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty() && trimmed.chars().any(char::is_alphanumeric)
}

fn extract_prefix_voice_prompt(trimmed: &str) -> Option<VoicePrompt> {
    let after_trigger = match_rewrite_this_prefix(trimmed)?;
    let rest = after_trigger.trim_start_matches([',', ':', '-', '—', ' ', '\t']);
    if rest.is_empty() {
        return None;
    }
    // Select the earliest valid separator in text order (`\n`, `:` + whitespace,
    // or `.` / `!` / `?` + whitespace) so a later colon or newline inside the
    // dictated body never steals part of the body into the instruction.
    let mut in_quote: Option<char> = None;
    for (idx, ch) in rest.char_indices() {
        if let Some(close) = in_quote {
            if ch == close {
                in_quote = None;
            }
            continue;
        }
        if let Some(close) = match ch {
            '"' => Some('"'),
            '“' => Some('”'),
            _ => None,
        } {
            in_quote = Some(close);
            continue;
        }
        let next_idx = idx + ch.len_utf8();
        let after = &rest[next_idx..];
        let is_separator = match ch {
            '\n' => true,
            ':' => after.chars().next().is_some_and(char::is_whitespace),
            '.' | '!' | '?' => {
                let abbrev = ch == '.' && ends_with_abbreviation(&rest[..idx]);
                !abbrev && after.chars().next().is_some_and(char::is_whitespace)
            }
            _ => false,
        };
        if is_separator {
            let instruction = clean_instruction(&rest[..idx])?;
            let body = after.trim();
            return has_substantive_text(body).then(|| VoicePrompt {
                instruction,
                body: body.to_owned(),
            });
        }
    }
    None
}

fn extract_suffix_voice_prompt(trimmed: &str) -> Option<VoicePrompt> {
    let mut in_quote: Option<char> = None;
    let mut candidate: Option<(usize, usize)> = None;
    for (idx, ch) in trimmed.char_indices() {
        if let Some(close) = in_quote {
            if ch == close {
                in_quote = None;
            }
            continue;
        }
        if let Some(close) = match ch {
            '"' => Some('"'),
            '“' => Some('”'),
            _ => None,
        } {
            in_quote = Some(close);
            continue;
        }
        if matches!(ch, '.' | '!' | '?' | ';' | '\n' | '—') {
            let after_mark = idx + ch.len_utf8();
            let skipped = trimmed[after_mark..].len()
                - trimmed[after_mark..]
                    .trim_start_matches([' ', '\t', '\n', '\r'])
                    .len();
            let start = after_mark + skipped;
            if start < trimmed.len() && match_rewrite_this_prefix(&trimmed[start..]).is_some() {
                let body_end = if matches!(ch, '.' | '!' | '?') {
                    after_mark
                } else {
                    idx
                };
                candidate = Some((body_end, start));
            }
        }
    }
    let (body_end, trigger_start) = candidate?;
    let body = trimmed[..body_end].trim();
    if !has_substantive_text(body) {
        return None;
    }
    let after_trigger = match_rewrite_this_prefix(&trimmed[trigger_start..])?;
    let trimmed_inst = after_trigger
        .trim_start_matches([',', ':', '-', '—', ' ', '\t'])
        .trim_end();
    // Ensure "rewrite this" is the final sentence/line, not mid-passage.
    let without_final_mark = trimmed_inst.trim_end_matches(['.', '!', '?']);
    if without_final_mark.contains('\n')
        || without_final_mark.char_indices().any(|(i, c)| {
            let abbrev = c == '.' && ends_with_abbreviation(&without_final_mark[..i]);
            !abbrev
                && matches!(c, '.' | '!' | '?')
                && without_final_mark[i + c.len_utf8()..].starts_with(char::is_whitespace)
        })
    {
        return None;
    }
    let instruction = clean_instruction(trimmed_inst)?;
    Some(VoicePrompt {
        instruction,
        body: body.to_owned(),
    })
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
    fn sound_cues_default_off_and_load_from_older_configs() {
        let old: UserConfig = serde_json::from_str(r#"{"model":"tiny.en"}"#).unwrap();
        assert!(!old.sound_effects);
        assert_eq!(old.recording_playback, RecordingPlayback::Unchanged);
        assert_eq!(
            serde_json::from_str::<RecordingPlayback>(r#""pause""#).unwrap(),
            RecordingPlayback::Pause
        );
        assert_eq!(old.recording_duck_volume, 0.2);
        assert!(!old.speakers_only);
        assert_eq!(old.sound_effect_volume, 0.5);
        assert_eq!(old.sound_theme, SoundTheme::Classic);
        let new: UserConfig = serde_json::from_str(
            r#"{"model":"tiny.en","sound_effects":true,"sound_effect_volume":0.2,"sound_theme":"click"}"#,
        )
        .unwrap();
        assert!(new.sound_effects);
        assert_eq!(new.sound_effect_volume, 0.2);
        assert_eq!(new.sound_theme, SoundTheme::Click);
        let lowered: UserConfig = serde_json::from_str(
            r#"{"model":"tiny.en","recording_duck_volume":0.4,"speakers_only":true}"#,
        )
        .unwrap();
        assert_eq!(lowered.recording_duck_volume, 0.4);
        assert!(lowered.speakers_only);
        let saved = serde_json::to_string(&new).unwrap();
        assert!(saved.contains(r#""sound_theme":"click""#));
    }

    #[test]
    fn transforms_preserve_raw_and_reject_cancelled_results() {
        let mut machine = SessionMachine::default();
        let id = machine.start().unwrap();
        machine.transition(id, SessionPhase::Finalizing).unwrap();
        machine.transition(id, SessionPhase::Transcribing).unwrap();
        let transcript = machine
            .finish(
                id,
                "rough request".into(),
                &[],
                &TextCleanupOptions::default(),
            )
            .unwrap();
        assert_eq!(transcript.raw, "rough request");
        machine.transition(id, SessionPhase::Transforming).unwrap();
        assert_eq!(machine.start(), Err(SessionError::Busy));
        machine.finish_transform(id).unwrap();
        machine.transition(id, SessionPhase::Transforming).unwrap();
        machine.cancel();
        assert_eq!(machine.finish_transform(id), Err(SessionError::Stale));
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
        assert_eq!(AppStyle::Chat.finish("你好。".into()), "你好");
        assert_eq!(AppStyle::Chat.finish("真的？".into()), "真的？");
        let raw = AppStyle::Raw.options(&TextCleanupOptions::default());
        assert_eq!(
            clean_text_with_options("git status", &[], &raw),
            "git status"
        );
    }
    #[test]
    fn shortcut_mode_reads_the_old_tap_switch_and_keeps_it_for_older_builds() {
        let load = |json: &str| serde_json::from_str::<UserConfig>(json).unwrap();
        assert_eq!(
            load(r#"{"model":"tiny.en"}"#).shortcut_mode(),
            ShortcutMode::Hold
        );
        let old = r#"{"model":"tiny.en","tap_to_toggle":true}"#;
        assert_eq!(load(old).shortcut_mode(), ShortcutMode::Tap);
        let mut config = load(old);
        config.set_shortcut_mode(ShortcutMode::HoldOrDoubleTap);
        let saved = serde_json::to_value(&config).unwrap();
        assert_eq!(saved["shortcut_mode"], "hold_or_double_tap");
        assert_eq!(saved["tap_to_toggle"], false);
        assert_eq!(
            load(&saved.to_string()).shortcut_mode(),
            ShortcutMode::HoldOrDoubleTap
        );
        config.set_shortcut_mode(ShortcutMode::Tap);
        assert!(config.tap_to_toggle);
        assert!(serde_json::to_value(UserConfig::default()).unwrap()["shortcut_mode"].is_null());
        assert!(ShortcutMode::DoubleTapOnly.hands_free() && !ShortcutMode::Hold.hands_free());
    }

    #[test]
    fn a_raw_take_skips_cleanup_replacements_transforms_and_signature() {
        let mut config = UserConfig::default();
        config.replacements.push(Replacement {
            from: "hello".into(),
            to: "bye".into(),
            whole_word: true,
        });
        config.transforms.enabled = true;
        config.transforms.auto_apply = true;
        config.dictation_signature = "— sent by voice".into();
        config.vocabulary.push("Mumbl".into());
        config.app_profiles.push(AppProfile {
            app: "Slack".into(),
            style: AppStyle::Chat,
        });
        let raw = config.clone().raw();
        let said = "um hello comma new line scratch that two dollars";
        let clean =
            |c: &UserConfig| clean_text_with_options(said, &c.replacements, &c.text_cleanup);
        assert_ne!(clean(&config), said);
        assert_eq!(clean(&raw), said);
        assert!(!raw.transforms.enabled && raw.dictation_signature.is_empty());
        assert!(raw.app_profiles.is_empty() && raw.raw_take && !config.raw_take);
        // mumblctl and the running app agree on these names.
        let wire = |c| serde_json::to_string(&c).unwrap();
        assert_eq!(wire(ControlCommand::StartRaw), r#"{"command":"start_raw"}"#);
        assert_eq!(
            wire(ControlCommand::ToggleRaw),
            r#"{"command":"toggle_raw"}"#
        );
        // Recognition settings stay.
        assert_eq!(
            (raw.model, raw.vocabulary),
            (config.model, config.vocabulary)
        );
    }

    #[test]
    fn settings_are_read_and_changed_by_key() {
        let config = UserConfig::default();
        assert_eq!(
            config.setting("keep_history"),
            Some(serde_json::Value::Bool(false))
        );
        assert_eq!(
            config.setting("text_cleanup.english"),
            Some(serde_json::Value::Bool(true))
        );
        assert_eq!(config.setting("nope"), None);
        let changed = config.with_setting("keep_history", "true").unwrap();
        assert!(changed.keep_history);
        let changed = config.with_setting("indicator_position", "top").unwrap();
        assert_eq!(changed.indicator_position, IndicatorPosition::Top);
        let changed = config
            .with_setting("dictation_signature", "— sent by voice")
            .unwrap();
        assert_eq!(changed.dictation_signature, "— sent by voice");
        let changed = config.with_setting("dictation_signature", "42").unwrap();
        assert_eq!(changed.dictation_signature, "42");
        let changed = config.with_setting("unload_idle_minutes", "15").unwrap();
        assert_eq!(changed.unload_idle_minutes, Some(15));
        let changed = changed.with_setting("unload_idle_minutes", "null").unwrap();
        assert_eq!(changed.unload_idle_minutes, None);
        let changed = config
            .with_setting("text_cleanup.english", "false")
            .unwrap();
        assert!(!changed.text_cleanup.english);
        assert!(
            config
                .with_setting("nope", "1")
                .unwrap_err()
                .starts_with("Unknown")
        );
        assert!(config.with_setting("keep_history", "maybe").is_err());
        assert!(
            config
                .with_setting("indicator_position", "sideways")
                .is_err()
        );
        assert!(
            config
                .with_setting("vocabulary", "[]")
                .unwrap_err()
                .contains("several")
        );
        assert!(config.with_setting("text_cleanup", "{}").is_err());
        // List items are out of reach, even by index.
        let mut listed = config.clone();
        listed.vocabulary.push("NeMo".into());
        assert_eq!(listed.setting("vocabulary.0"), None);
        assert!(listed.with_setting("vocabulary.0", "bad,term").is_err());
        assert!(config.with_setting("sound_effect_volume", "1e100").is_err());
        assert!(config.with_setting("sound_effect_volume", "0.25").is_ok());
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
        assert_eq!(config.indicator_position, IndicatorPosition::Bottom);
        assert_eq!(config.compute_device, ComputeDevice::Auto);
        assert_eq!(config.unload_idle_minutes, None);
        assert!(config.avoid_bluetooth_microphone);
        assert!(!config.keep_on_clipboard);
        assert!(!config.live_text);
        assert!(!config.cancel_any_mode);
        let opted_in: UserConfig = serde_json::from_str(
            r#"{"microphone":null,"model":"base.en","automatic_delivery":true,"keep_history":true}"#,
        )
        .unwrap();
        assert!(opted_in.keep_history);
        assert_eq!(opted_in.history_keep_for, HistoryKeepFor::Forever);
        let week: UserConfig =
            serde_json::from_str(r#"{"model":"base.en","history_keep_for":"week"}"#).unwrap();
        assert_eq!(week.history_keep_for, HistoryKeepFor::Week);
        assert_eq!(HistoryKeepFor::Week.max_age_ms(), Some(7 * 24 * 3_600_000));
        assert_eq!(HistoryKeepFor::Forever.max_age_ms(), None);
    }
    fn entry(term: &str, sounds_like: &[&str]) -> VocabularyEntry {
        VocabularyEntry {
            term: term.into(),
            sounds_like: sounds_like.iter().map(|&s| s.into()).collect(),
        }
    }

    #[test]
    fn vocabulary_spellings_load_and_stay_out_of_older_fields() {
        let mut config: UserConfig = serde_json::from_str(
            r#"{"microphone":null,"model":"base.en","vocabulary":["Kubernetes","NeMo"]}"#,
        )
        .unwrap();
        assert_eq!(
            config.vocabulary_entries(),
            [entry("Kubernetes", &[]), entry("NeMo", &[])]
        );
        let saved = serde_json::to_value(&config).unwrap();
        assert!(saved.get("vocabulary_sounds_like").is_none());
        config.add_vocabulary("nemo", &["neemo".into()]);
        let saved = serde_json::to_value(&config).unwrap();
        // Older builds read `vocabulary` as plain strings.
        assert_eq!(
            saved["vocabulary"],
            serde_json::json!(["Kubernetes", "NeMo"])
        );
        assert_eq!(
            saved["vocabulary_sounds_like"],
            serde_json::json!({"NeMo": ["neemo"]})
        );
        let loaded: UserConfig = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded.vocabulary_entries(), config.vocabulary_entries());
    }

    #[test]
    fn vocabulary_csv_round_trips_and_merges_without_duplicates() {
        let mut config = UserConfig::default();
        config.add_vocabulary("NeMo", &["nemo".into()]);
        config.add_vocabulary("Kubernetes", &[]);
        let csv = vocabulary_csv(&config.vocabulary_entries());
        assert_eq!(csv, "NeMo,nemo\nKubernetes");
        assert_eq!(parse_vocabulary_csv(&csv), config.vocabulary_entries());

        // A spreadsheet export: quoted cells, CRLF, blank rows and trailing empty cells.
        let sheet = "\u{feff}\"nemo\",\"neemo\",\"NEMO\"\r\n\r\n Mumbl , mumble ,,\r\n,orphan\r\n";
        for v in parse_vocabulary_csv(sheet) {
            config.add_vocabulary(&v.term, &v.sounds_like);
        }
        assert_eq!(
            vocabulary_csv(&config.vocabulary_entries()),
            "NeMo,nemo,neemo\nKubernetes\nMumbl,mumble"
        );

        // Commas and quotes inside a cell survive the round trip.
        let odd = vec![VocabularyEntry {
            term: "Acme, Inc.".into(),
            sounds_like: vec!["say \"hi\"".into(), " edge ".into()],
        }];
        let csv = vocabulary_csv(&odd);
        assert_eq!(csv, "\"Acme, Inc.\",\"say \"\"hi\"\"\",\" edge \"");
        assert_eq!(parse_vocabulary_csv(&csv)[0].term, "Acme, Inc.");
        assert_eq!(
            parse_vocabulary_csv(&csv)[0].sounds_like,
            ["say \"hi\"", "edge"]
        );
        // A quoted line break is kept too, rather than splitting the cell into rows.
        assert!(parse_vocabulary_csv("Good\nBad,\"one\ntwo\"")[1].sounds_like[0].contains('\n'));
        // Tabs are kept for the caller to reject.
        assert_eq!(
            parse_vocabulary_csv("Bad,\talias")[0].sounds_like,
            ["\talias"]
        );
    }

    #[test]
    fn sounds_like_spellings_become_the_term_after_phrase_replacements() {
        let mut config = UserConfig::default();
        config.add_vocabulary("NeMo", &["nemo".into(), "knee mo".into()]);
        config.add_vocabulary("Mumbl", &["mumble".into()]);
        config.add_vocabulary("OpenAPI", &["open api".into()]);
        config.replacements.push(Replacement {
            from: "mumble app".into(),
            to: "Mumbl".into(),
            whole_word: true,
        });
        let options = TextCleanupOptions {
            sounds_like: config.sounds_like_replacements(),
            ..Default::default()
        };
        let clean = |text| clean_text_with_options(text, &config.replacements, &options);
        assert_eq!(
            clean("nemo and Knee Mo train nemotron"),
            "NeMo and NeMo train nemotron."
        );
        // The phrase replacement runs first, so it still sees "mumble".
        assert_eq!(
            clean("open the mumble app in mumble"),
            "Open the Mumbl in Mumbl."
        );
        // Spellings leave the built-in casing of "API" alone.
        assert_eq!(clean("the api of open api"), "The API of OpenAPI.");
    }

    #[test]
    fn adding_vocabulary_merges_spellings_without_duplicates() {
        let mut config = UserConfig::default();
        assert!(config.add_vocabulary(" NeMo ", &["nemo".into()]));
        assert!(!config.add_vocabulary("nemo", &["NEMO".into(), " neemo ".into(), "".into()]));
        assert_eq!(
            config.vocabulary_entries(),
            [entry("NeMo", &["nemo", "neemo"])]
        );
        config.add_vocabulary("Vim", &[]);
        assert!(config.remove_vocabulary("NEMO"));
        assert!(!config.remove_vocabulary("NeMo"));
        assert!(config.vocabulary_sounds_like.is_empty());
        assert_eq!(config.vocabulary, ["Vim"]);
    }

    #[test]
    fn long_takes_and_indicator_position_round_trip() {
        assert_eq!(MAX_RECORDING_SECONDS, 1800);
        for position in IndicatorPosition::ALL {
            let config = UserConfig {
                indicator_position: position,
                ..UserConfig::default()
            };
            let json = serde_json::to_string(&config).unwrap();
            let loaded: UserConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(loaded.indicator_position, position);
        }
        assert_eq!(
            serde_json::to_string(&IndicatorPosition::Top).unwrap(),
            r#""top""#
        );
    }

    #[test]
    fn live_text_round_trips() {
        let config = UserConfig {
            live_text: true,
            ..UserConfig::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        assert!(serde_json::from_str::<UserConfig>(&json).unwrap().live_text);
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
    fn cjk_pieces_join_without_inserting_spaces() {
        let pieces = [
            piece(0, 900, "今天天气很好"),
            piece(1100, 1200, " "),
            piece(1300, 1900, " 我们去公园吧 "),
        ];
        assert_eq!(join_pieces(&pieces), "今天天气很好我们去公园吧");
        let quotes = [piece(0, 400, "“你好”"), piece(500, 900, "“世界”")];
        assert_eq!(join_pieces(&quotes), "“你好”“世界”");
        let english = [piece(0, 400, "“Hello”"), piece(500, 900, "“world”")];
        assert_eq!(join_pieces(&english), "“Hello” “world”");
        let pieces = [
            piece(0, 900, "「東京"),
            piece(1000, 1200, "に行きます。」"),
            piece(3700, 4000, "次は"),
            piece(7000, 7500, "カフェです！"),
        ];
        assert_eq!(
            join_pieces(&pieces),
            "「東京に行きます。」\n\n次はカフェです！"
        );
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

    #[test]
    fn transform_timeout_and_signature_defaults_are_backward_compatible() {
        let config: UserConfig =
            serde_json::from_str(r#"{"microphone":null,"model":"tiny.en"}"#).unwrap();
        assert_eq!(
            config.transforms.timeout_secs,
            DEFAULT_TRANSFORM_TIMEOUT_SECS
        );
        assert!(!config.transforms.voice_prompt);
        assert!(config.dictation_signature.is_empty());
        assert!(!config.text_cleanup.spoken_clipboard_splice);

        let low = TransformConfig {
            timeout_secs: 0,
            ..Default::default()
        };
        assert_eq!(low.clamped_timeout_secs(), MIN_TRANSFORM_TIMEOUT_SECS);
        let high = TransformConfig {
            timeout_secs: 9_999,
            ..Default::default()
        };
        assert_eq!(high.clamped_timeout_secs(), MAX_TRANSFORM_TIMEOUT_SECS);
    }

    #[test]
    fn dictation_signature_appends_safely_and_skips_terminals() {
        assert_eq!(
            apply_dictation_signature("See you tomorrow.", "— Dictated with Mumbl", false),
            "See you tomorrow. — Dictated with Mumbl"
        );
        assert_eq!(
            apply_dictation_signature(" Next sentence.\n", "(voice)", false),
            " Next sentence. (voice)\n"
        );
        // Terminals never receive a signature.
        assert_eq!(
            apply_dictation_signature("git status", "— Dictated with Mumbl", true),
            "git status"
        );
        // Empty, punctuation-only, or already signed outputs stay untouched.
        assert_eq!(apply_dictation_signature("\n", "(voice)", false), "\n");
        assert_eq!(apply_dictation_signature(".", "(voice)", false), ".");
        assert_eq!(
            apply_dictation_signature("Hello. (voice)", "(voice)", false),
            "Hello. (voice)"
        );
        assert_eq!(apply_dictation_signature("Hello.", "   ", false), "Hello.");
    }

    #[test]
    fn voice_prompt_extracts_prefix_suffix_and_respects_escapes() {
        assert_eq!(
            extract_voice_prompt(
                "Rewrite this as a polite email. Tell Sarah I cannot make Thursday."
            ),
            VoicePromptMatch::Prompt(VoicePrompt {
                instruction: "as a polite email".into(),
                body: "Tell Sarah I cannot make Thursday.".into(),
            })
        );
        // Earliest separator wins: a colon inside the dictated body stays in the body.
        assert_eq!(
            extract_voice_prompt(
                "Rewrite this as a polite email. Tell Sarah: I cannot make Thursday."
            ),
            VoicePromptMatch::Prompt(VoicePrompt {
                instruction: "as a polite email".into(),
                body: "Tell Sarah: I cannot make Thursday.".into(),
            })
        );
        assert_eq!(
            extract_voice_prompt(
                "Rewrite this, make it concise: We were thinking of delaying the launch."
            ),
            VoicePromptMatch::Prompt(VoicePrompt {
                instruction: "make it concise".into(),
                body: "We were thinking of delaying the launch.".into(),
            })
        );
        assert_eq!(
            extract_voice_prompt("Rewrite this for Dr. Smith. Tell him we arrive at 3:30."),
            VoicePromptMatch::Prompt(VoicePrompt {
                instruction: "for Dr. Smith".into(),
                body: "Tell him we arrive at 3:30.".into(),
            })
        );
        assert_eq!(
            extract_voice_prompt("Rewrite this in bullet points: \"first item and second item\""),
            VoicePromptMatch::Prompt(VoicePrompt {
                instruction: "in bullet points".into(),
                body: "\"first item and second item\"".into(),
            })
        );
        assert_eq!(
            extract_voice_prompt(
                "Tell Sarah I cannot make Thursday. Rewrite this as a polite email."
            ),
            VoicePromptMatch::Prompt(VoicePrompt {
                instruction: "as a polite email".into(),
                body: "Tell Sarah I cannot make Thursday.".into(),
            })
        );
        assert_eq!(
            extract_voice_prompt("Tell Sarah we are delayed. Rewrite this for Dr. Smith."),
            VoicePromptMatch::Prompt(VoicePrompt {
                instruction: "for Dr. Smith".into(),
                body: "Tell Sarah we are delayed.".into(),
            })
        );
        assert_eq!(
            extract_voice_prompt("Ship on Friday\nRewrite this in a friendly tone"),
            VoicePromptMatch::Prompt(VoicePrompt {
                instruction: "in a friendly tone".into(),
                body: "Ship on Friday".into(),
            })
        );
        // Literal escape strips only "literal ".
        assert_eq!(
            extract_voice_prompt("Literal rewrite this as a list. Buy milk."),
            VoicePromptMatch::Escaped("Rewrite this as a list. Buy milk.".into())
        );
        // Ordinary prose and single-sentence directives are not hijacked.
        for prose in [
            "Rewrite this function to avoid allocations.",
            "I think we should rewrite this module before merging.",
            "He said \"Rewrite this nicely.\"",
            "Intro sentence. Rewrite this concisely. Actually never mind.",
            "Done. Rewrite this.",
            "Rewrite this: ",
        ] {
            assert_eq!(
                extract_voice_prompt(prose),
                VoicePromptMatch::None,
                "{prose}"
            );
        }
    }
}
