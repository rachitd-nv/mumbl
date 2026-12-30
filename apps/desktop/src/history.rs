//! Transcript history: kept in memory for Settings and, when the user opts in,
//! in a private JSON-lines file so past dictations survive restarts.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Oldest entries are dropped beyond this many.
pub(crate) const MAX_ENTRIES: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct HistoryEntry {
    /// Milliseconds since the Unix epoch; also identifies the entry.
    pub(crate) at: i64,
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) raw: String,
    /// Application the text was dictated into, when known.
    #[serde(default)]
    pub(crate) app: Option<String>,
    /// Speech model that recognised it, when known.
    #[serde(default)]
    pub(crate) model: Option<String>,
    /// File name of the take's recording in the snippets folder, when Save
    /// audio snippets was on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) audio: Option<String>,
    /// Dictated raw, without cleanup.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) raw_take: bool,
    /// True when Keep transcripts was off at start or completion. Saved entries default to false.
    #[serde(skip)]
    pub(crate) memory_only: bool,
}

impl HistoryEntry {
    /// The recording's path under `snippets`. Only names Mumbl generates are
    /// accepted, so a hand-edited history file can't point anywhere else.
    pub(crate) fn audio_in(&self, snippets: &Path) -> Option<PathBuf> {
        self.audio
            .as_deref()
            .filter(|name| {
                name.len() < 100
                    && name.starts_with("snippet-")
                    && name.ends_with(".wav")
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
                    && !name.contains("..")
            })
            .map(|name| snippets.join(name))
    }

    /// Case-insensitive match on the final and raw text and the app, or a model
    /// name that starts with the query. `query` must already be lowercase.
    pub(crate) fn matches(&self, query: &str) -> bool {
        [Some(&self.text), Some(&self.raw), self.app.as_ref()]
            .into_iter()
            .flatten()
            .any(|field| field.to_lowercase().contains(query))
            || self.matches_model(query)
    }

    /// Model matches are shown in the row, since the model is otherwise hidden.
    pub(crate) fn matches_model(&self, query: &str) -> bool {
        !query.is_empty()
            && self
                .model
                .as_ref()
                .is_some_and(|model| model.to_lowercase().starts_with(query))
    }
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Entries on disk, oldest first. Unreadable lines are skipped.
#[cfg(test)]
pub(crate) fn load_from(path: &Path) -> Vec<HistoryEntry> {
    read_from(path).unwrap_or_default()
}

/// Like `load_from`, but fails when the file exists and can't be read, so a
/// caller about to rewrite it never mistakes that for an empty history.
pub(crate) fn read_from(path: &Path) -> Result<Vec<HistoryEntry>> {
    let mut entries = read_all(path)?;
    let excess = entries.len().saturating_sub(MAX_ENTRIES);
    entries.drain(..excess);
    Ok(entries)
}

/// Every readable entry, even past `MAX_ENTRIES`, so pruning sees the whole file.
pub(crate) fn read_all(path: &Path) -> Result<Vec<HistoryEntry>> {
    let bytes = match fs::read(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        read => read.context("read transcript history")?,
    };
    // Lossy, so one corrupt line can't hide every entry after it.
    Ok(String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

/// Drop saved entries older than `keep_for` allows; true when any went.
/// Session-only entries stay until quit, and entries dated after `now`
/// (the clock moved back) stay too.
pub(crate) fn drop_expired(
    entries: &mut Vec<HistoryEntry>,
    keep_for: mumbl_core::HistoryKeepFor,
    now: i64,
) -> bool {
    let Some(max_age) = keep_for.max_age_ms() else {
        return false;
    };
    let before = entries.len();
    entries.retain(|entry| entry.memory_only || now.saturating_sub(entry.at) <= max_age);
    entries.len() != before
}

/// Delete the entry's linked recording. A missing file is fine.
pub(crate) fn delete_audio(snippets: &Path, entry: &HistoryEntry) -> Result<()> {
    match entry.audio_in(snippets) {
        Some(path) => delete_file(&path).with_context(|| format!("delete {}", path.display())),
        None => Ok(()),
    }
}

fn open(append: bool, path: &Path) -> Result<fs::File> {
    fs::create_dir_all(path.parent().context("history path has no parent")?)?;
    Ok(fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .mode(0o600)
        .open(path)?)
}

pub(crate) fn append_to(path: &Path, entry: &HistoryEntry) -> Result<()> {
    let mut file = open(true, path)?;
    writeln!(file, "{}", serde_json::to_string(entry)?)?;
    Ok(())
}

/// Rewrite the saved entries after trimming the in-memory history or deleting one.
pub(crate) fn rewrite_to(path: &Path, entries: &[HistoryEntry]) -> Result<()> {
    let temporary = path.with_extension("jsonl.tmp");
    let mut file = open(false, &temporary)?;
    for entry in entries.iter().filter(|entry| !entry.memory_only) {
        writeln!(file, "{}", serde_json::to_string(entry)?)?;
    }
    replace_file(file, &temporary, path)
}

/// Publish a fully written temporary file over `path` so a crash or power
/// loss leaves either the old or the new contents, never an empty file.
pub(crate) fn replace_file(file: fs::File, temporary: &Path, path: &Path) -> Result<()> {
    file.sync_all()?;
    drop(file);
    fs::rename(temporary, path)?;
    if let Some(parent) = path.parent() {
        // Some filesystems refuse to sync a directory; the rename already landed.
        let _ = fs::File::open(parent).and_then(|directory| directory.sync_all());
    }
    Ok(())
}

pub(crate) fn saved_copies_exist(path: &Path) -> bool {
    path.try_exists().unwrap_or(true)
        || path
            .with_extension("jsonl.tmp")
            .try_exists()
            .unwrap_or(true)
}

pub(crate) fn delete_at(path: &Path) -> Result<()> {
    let history = delete_file(path);
    let temporary = delete_file(&path.with_extension("jsonl.tmp"));
    history.and(temporary)
}

fn delete_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

fn local(ms: i64) -> libc::tm {
    let seconds = (ms / 1000) as libc::time_t;
    // SAFETY: localtime_r writes only into the provided, zero-initialised tm.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut tm);
        tm
    }
}

/// Minutes after local midnight, right now.
pub(crate) fn local_minutes_now() -> f64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let tm = local(now.as_millis() as i64);
    f64::from(tm.tm_hour * 60 + tm.tm_min) + f64::from(tm.tm_sec) / 60.
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// Local calendar day, for grouping.
pub(crate) fn day_key(ms: i64) -> (i32, i32) {
    let tm = local(ms);
    (tm.tm_year, tm.tm_yday)
}

/// "Today", "Yesterday", "Mon, Sep 28", or with the year when it differs.
pub(crate) fn day_label(ms: i64, now: i64) -> String {
    let day = day_key(ms);
    if day == day_key(now) {
        return "Today".into();
    }
    if day == day_key(now - 86_400_000) {
        return "Yesterday".into();
    }
    let tm = local(ms);
    let weekday = WEEKDAYS[tm.tm_wday.clamp(0, 6) as usize];
    let month = MONTHS[tm.tm_mon.clamp(0, 11) as usize];
    if tm.tm_year == local(now).tm_year {
        format!("{weekday}, {month} {}", tm.tm_mday)
    } else {
        format!("{month} {}, {}", tm.tm_mday, tm.tm_year + 1900)
    }
}

/// Local time of day, "09:41".
pub(crate) fn time_label(ms: i64) -> String {
    let tm = local(ms);
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_group_by_local_day() {
        let now = now_ms();
        assert_eq!(day_label(now, now), "Today");
        assert_eq!(day_label(now - 86_400_000, now), "Yesterday");
        let old = day_label(now - 400 * 86_400_000, now);
        assert!(old.contains(", "), "{old}");
        assert_eq!(time_label(now).len(), 5);
    }

    #[test]
    fn entries_round_trip_and_tolerate_old_fields() {
        let entry: HistoryEntry = serde_json::from_str(r#"{"at":1,"text":"hi"}"#).unwrap();
        assert_eq!(entry.raw, "");
        assert!(entry.app.is_none() && entry.model.is_none() && entry.audio.is_none());
        assert!(!entry.memory_only);
        let encoded = serde_json::to_string(&entry).unwrap();
        assert!(!encoded.contains("memory_only") && !encoded.contains("audio"));
        assert_eq!(
            serde_json::from_str::<HistoryEntry>(&encoded).unwrap(),
            entry
        );
    }

    #[test]
    fn history_file_is_private_bounded_and_deletable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mumbl/history.jsonl");
        assert!(load_from(&path).is_empty());
        let entry = |at| HistoryEntry {
            at,
            text: format!("entry {at}"),
            raw: String::new(),
            app: None,
            model: None,
            audio: None,
            raw_take: false,
            memory_only: false,
        };
        append_to(&path, &entry(1)).unwrap();
        append_to(&path, &entry(2)).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(load_from(&path), vec![entry(1), entry(2)]);

        let entries: Vec<_> = (0..=MAX_ENTRIES as i64).map(entry).collect();
        rewrite_to(&path, &entries).unwrap();
        assert_eq!(load_from(&path), entries[1..]);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"not json\n")
            .unwrap();
        assert_eq!(load_from(&path), entries[1..]);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\xff\n")
            .unwrap();
        append_to(&path, &entry(MAX_ENTRIES as i64 + 1)).unwrap();
        assert_eq!(
            load_from(&path),
            entries[2..]
                .iter()
                .cloned()
                .chain([entry(MAX_ENTRIES as i64 + 1)])
                .collect::<Vec<_>>()
        );
        rewrite_to(&path, &entries[1..]).unwrap();
        assert_eq!(load_from(&path), entries[1..]);
        assert!(!path.with_extension("jsonl.tmp").exists());
        delete_at(&path).unwrap();
        delete_at(&path).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn expired_saved_entries_are_dropped_but_session_ones_stay() {
        use mumbl_core::HistoryKeepFor;
        let entry = |at| HistoryEntry {
            at,
            text: String::new(),
            raw: String::new(),
            app: None,
            model: None,
            audio: None,
            raw_take: false,
            memory_only: false,
        };
        let day = HistoryKeepFor::Day.max_age_ms().unwrap();
        let now = 100 * day;
        let mut entries: Vec<_> = [now - 2 * day, now - day + 1, now, now + day]
            .into_iter()
            .map(entry)
            .collect();
        let all = entries.clone();
        assert!(!drop_expired(&mut entries, HistoryKeepFor::Forever, now));
        assert_eq!(entries, all);
        assert!(drop_expired(&mut entries, HistoryKeepFor::Day, now));
        assert_eq!(entries, all[1..]);
        let mut session = vec![HistoryEntry {
            raw_take: false,
            memory_only: true,
            ..entry(0)
        }];
        assert!(!drop_expired(&mut session, HistoryKeepFor::Week, now));
        assert_eq!(session.len(), 1);
    }

    #[test]
    fn search_matches_raw_app_and_model() {
        let entry = HistoryEntry {
            at: 1,
            text: "Ship it Friday.".into(),
            raw: "ship it friday period".into(),
            app: Some("Slack".into()),
            model: Some("parakeet-unified-en".into()),
            audio: None,
            raw_take: false,
            memory_only: false,
        };
        for query in ["friday.", "period", "slack", "parakeet"] {
            assert!(entry.matches(query), "{query}");
        }
        assert!(entry.matches_model("parakeet") && !entry.matches_model("slack"));
        assert!(!entry.matches("monday") && !entry.matches("unified"));
    }

    #[test]
    fn recordings_resolve_only_inside_the_snippets_folder() {
        let dir = tempfile::tempdir().unwrap();
        let snippets = dir.path().join("snippets");
        fs::create_dir(&snippets).unwrap();
        let entry = |audio: &str| HistoryEntry {
            at: 1,
            text: String::new(),
            raw: String::new(),
            app: None,
            model: None,
            audio: Some(audio.into()),
            raw_take: false,
            memory_only: false,
        };
        let ours = entry("snippet-1-2-3.wav");
        let outside = dir.path().join("snippet-x.wav");
        fs::write(snippets.join("snippet-1-2-3.wav"), b"RIFF").unwrap();
        fs::write(&outside, b"RIFF").unwrap();
        let foreign = [
            entry("../snippet-x.wav"),
            entry(outside.to_str().unwrap()),
            entry("notes.wav"),
            entry("snippet-1.mp3"),
            entry("snippet-\u{0}.wav"),
            entry(&format!("snippet-{}.wav", "1".repeat(300))),
        ];
        assert!(foreign.iter().all(|e| e.audio_in(&snippets).is_none()));
        assert_eq!(
            ours.audio_in(&snippets),
            Some(snippets.join("snippet-1-2-3.wav"))
        );
        for entry in foreign.iter().chain([&ours]) {
            delete_audio(&snippets, entry).unwrap();
        }
        assert!(outside.exists() && !snippets.join("snippet-1-2-3.wav").exists());
        // Already gone is fine; a file that can't be removed is reported.
        delete_audio(&snippets, &ours).unwrap();
        fs::create_dir(snippets.join("snippet-1-2-3.wav")).unwrap();
        assert!(delete_audio(&snippets, &ours).is_err());
        let line = serde_json::to_string(&ours).unwrap();
        assert_eq!(serde_json::from_str::<HistoryEntry>(&line).unwrap(), ours);
    }
}
