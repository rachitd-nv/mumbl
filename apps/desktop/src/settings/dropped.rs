//! Dropping recordings onto Settings writes a transcript beside each one.

use super::*;
use anyhow::{Context, Result, bail};
use std::{
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};

/// What Settings shows about dropped files.
#[derive(Default)]
pub(crate) struct Dropped {
    pub(super) message: String,
    /// A file is being transcribed; further drops wait for it.
    pub(super) busy: bool,
}

/// `mumblctl transcribe`'s exit code for a recording without speech.
const NO_SPEECH: i32 = 4;

impl MumblApp {
    pub(super) fn accept_dropped_files(&mut self, ui: &egui::Ui) {
        let files: Vec<PathBuf> = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_owned())
                .collect()
        });
        let status = self.settings_cache.dropped.clone();
        if lock(&status).busy {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        if files.is_empty() {
            return;
        }
        {
            let mut current = lock(&status);
            if current.busy {
                current.message =
                    "Still transcribing. Drop the next recording when this one finishes.".into();
                return;
            }
            current.busy = true;
        }
        ui.ctx().request_repaint();
        thread::spawn(move || {
            let mut results = Vec::new();
            for file in files {
                let name = file
                    .file_name()
                    .unwrap_or(file.as_os_str())
                    .to_string_lossy();
                lock(&status).message = format!("Transcribing {name}…");
                results.push(match transcribe_beside(&mumblctl(), &file) {
                    Ok(Some(text)) => format!("Wrote {}", text.display()),
                    Ok(None) => format!("No speech found in {name}."),
                    Err(error) => format!("Could not transcribe {name}: {error:#}"),
                });
            }
            *lock(&status) = Dropped {
                message: results.join("\n"),
                busy: false,
            };
        });
    }
}

fn mumblctl() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("mumblctl")))
        .filter(|sibling| sibling.is_file())
        .unwrap_or_else(|| "mumblctl".into())
}

/// Runs `mumblctl transcribe` on `source` and writes its text to a new
/// `<stem>.txt` beside it, or `<stem> (2).txt` and so on: never over an
/// existing file. `None` when the recording holds no speech.
pub(super) fn transcribe_beside(mumblctl: &Path, source: &Path) -> Result<Option<PathBuf>> {
    // shortcut: no timeout, and quitting Mumbl leaves a running mumblctl to
    // finish unseen; add both if users report hung or orphaned transcriptions.
    // A named pipe or device could block the transcription forever.
    anyhow::ensure!(
        std::fs::metadata(source).is_ok_and(|m| m.is_file()),
        "not a regular file"
    );
    let output = Command::new(mumblctl)
        .arg("transcribe")
        .arg(source)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("could not run {}", mumblctl.display()))?;
    match output.status.code() {
        Some(0) => {}
        Some(NO_SPEECH) => return Ok(None),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // mumblctl prints `Error: <reason>` and then any `Caused by:` detail.
            let reason = stderr
                .lines()
                .find_map(|l| l.strip_prefix("Error: "))
                .or_else(|| stderr.lines().rfind(|l| !l.trim().is_empty()));
            bail!("{}", reason.unwrap_or("mumblctl transcribe failed").trim());
        }
    }
    // Written privately in full first, so a full disk leaves no partial file.
    let mut text = tempfile::NamedTempFile::new_in(source.parent().unwrap_or(Path::new(".")))?;
    text.write_all(&output.stdout)?;
    let stem = source.file_stem().unwrap_or(source.as_os_str());
    for n in 1..=100 {
        let mut name = stem.to_os_string();
        if n > 1 {
            name.push(format!(" ({n})"));
        }
        name.push(".txt");
        let path = source.with_file_name(name);
        match text.persist_noclobber(&path) {
            Ok(_) => return Ok(Some(path)),
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => text = error.file,
            Err(error) => return Err(error.error.into()),
        }
    }
    bail!("too many transcripts already sit beside it")
}

pub(super) fn status(dropped: &Arc<Mutex<Dropped>>) -> Option<String> {
    let current = lock(dropped);
    (!current.message.is_empty()).then(|| current.message.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_mumblctl(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("mumblctl");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Another test's fork can briefly hold the just-written script open (ETXTBSY).
        for _ in 0..50 {
            match Command::new(&path).output() {
                Err(e) if e.kind() == ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                _ => break,
            }
        }
        path
    }

    #[test]
    fn writes_the_transcript_beside_the_recording_without_clobbering() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("talk.mp3");
        std::fs::write(&source, b"audio").unwrap();
        std::fs::write(dir.path().join("talk.txt"), b"mine").unwrap();
        let ok = fake_mumblctl(
            dir.path(),
            r#"[ "$1" = transcribe ] && echo "Hello $(basename "$2")""#,
        );
        let written = transcribe_beside(&ok, &source).unwrap().unwrap();
        assert_eq!(written, dir.path().join("talk (2).txt"));
        assert_eq!(
            std::fs::read_to_string(&written).unwrap(),
            "Hello talk.mp3\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("talk.txt")).unwrap(),
            "mine"
        );
        let next = transcribe_beside(&ok, &source).unwrap().unwrap();
        assert_eq!(next, dir.path().join("talk (3).txt"));
    }

    #[test]
    fn reports_no_speech_and_failures_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("memo.wav");
        std::fs::write(&source, b"audio").unwrap();
        let silent = fake_mumblctl(dir.path(), "echo 'No speech found' >&2; exit 4");
        assert!(transcribe_beside(&silent, &source).unwrap().is_none());
        let broken = fake_mumblctl(
            dir.path(),
            "echo loading >&2; printf 'Error: memo.wav is not an audio or video format Mumbl can read\\n\\nCaused by:\\n    end of stream\\n' >&2; exit 1",
        );
        let error = transcribe_beside(&broken, &source).unwrap_err();
        assert_eq!(
            error.to_string(),
            "memo.wav is not an audio or video format Mumbl can read"
        );
        let missing = transcribe_beside(&dir.path().join("none"), &source).unwrap_err();
        assert!(format!("{missing:#}").contains("could not run"));
        let fifo = dir.path().join("pipe.wav");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let pipe = transcribe_beside(&silent, &fifo).unwrap_err();
        assert_eq!(pipe.to_string(), "not a regular file");
        assert!(!dir.path().join("memo.txt").exists());
    }
}
