//! The Unix-socket control server behind `mumblctl`.

use crate::session::{Shared, lock};
use anyhow::{Context, Result, bail};
use eframe::egui;
use mumbl_core::{ControlCommand, ControlResponse};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::OpenOptionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{Arc, atomic::Ordering},
    thread,
};

pub(crate) fn start_control_server(shared: Arc<Shared>, socket: &Path) -> Result<()> {
    // Two launches can both find a stale socket; this lock lets only one
    // replace it. It is held until the process exits, and close-on-exec
    // keeps worker processes from inheriting it.
    let instance = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(socket.with_extension("lock"))?;
    if instance.try_lock().is_err() {
        bail!("another Mumbl instance is already running")
    }
    std::mem::forget(instance);
    if socket.exists() {
        if UnixStream::connect(socket).is_ok() {
            bail!("another Mumbl instance is already running")
        }
        fs::remove_file(socket)?;
    }
    let listener = UnixListener::bind(socket)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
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

pub(crate) fn handle_client(mut stream: UnixStream, shared: Arc<Shared>) -> Result<()> {
    let mut line = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut line)?;
    let Ok(command) = serde_json::from_str::<ControlCommand>(&line) else {
        // A newer mumblctl after an upgrade, talking to the copy still running.
        let response = ControlResponse {
            ok: false,
            message: "This Mumbl does not know that command. Restart Mumbl to finish updating."
                .into(),
            phase: Some(lock(&shared.machine).phase()),
        };
        serde_json::to_writer(&mut stream, &response)?;
        stream.write_all(b"\n")?;
        return Ok(());
    };
    let response = execute(shared, command);
    serde_json::to_writer(&mut stream, &response)?;
    stream.write_all(b"\n")?;
    Ok(())
}

/// Runs one command for `mumblctl` or the tray menu.
pub(crate) fn execute(shared: Arc<Shared>, command: ControlCommand) -> ControlResponse {
    let mut message = None;
    let result = match command {
        ControlCommand::Toggle => shared.toggle(false),
        ControlCommand::ToggleRaw => shared.toggle(true),
        ControlCommand::Start => shared.start_recording(),
        ControlCommand::StartRaw => shared.start_take(true).map(|_| ()),
        ControlCommand::Stop => shared.stop_recording(),
        ControlCommand::Cancel => {
            shared.cancel();
            Ok(())
        }
        ControlCommand::CopyLast => shared.copy_last(),
        ControlCommand::PasteLast => shared.paste_last(),
        ControlCommand::Show | ControlCommand::Setup => {
            if matches!(command, ControlCommand::Setup) {
                shared.show_setup_requested.store(true, Ordering::SeqCst);
            }
            shared.show_settings_requested.store(true, Ordering::SeqCst);
            if let Some(ctx) = lock(&shared.context).as_ref() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.request_repaint();
            }
            Ok(())
        }
        ControlCommand::Status => Ok(()),
        ControlCommand::VocabularyList => {
            let entries = lock(&shared.config).vocabulary_entries();
            message = Some(mumbl_core::vocabulary_text(&entries));
            Ok(())
        }
        ControlCommand::VocabularyAdd { term, sounds_like }
            if invalid_vocabulary(&term, &sounds_like) =>
        {
            Err(anyhow::anyhow!(
                "A term can't be empty, and neither a term nor a spelling can contain a comma or line break."
            ))
        }
        ControlCommand::VocabularyAdd { term, sounds_like } => {
            let mut added = false;
            shared
                .update_config(|c| added = c.add_vocabulary(&term, &sounds_like))
                .map(|()| {
                    let verb = if added { "Added" } else { "Updated" };
                    message = Some(format!("{verb} {}.", term.trim()));
                })
        }
        ControlCommand::VocabularyExport => {
            export_vocabulary(&shared).map(|csv| message = Some(csv))
        }
        ControlCommand::VocabularyImport { csv } => {
            import_vocabulary(&shared, &csv).map(|text| message = Some(text))
        }
        ControlCommand::VocabularyRemove { term } => {
            let mut removed = false;
            shared
                .update_config(|c| removed = c.remove_vocabulary(&term))
                .and_then(|()| {
                    anyhow::ensure!(removed, "{} is not in the vocabulary.", term.trim());
                    message = Some(format!("Removed {}.", term.trim()));
                    Ok(())
                })
        }
        ControlCommand::ModelList { json } => {
            let active = lock(&shared.config).model.clone();
            message = Some(model_list(&active, json, |name| {
                mumbl_asr::model_path(name).is_file()
            }));
            Ok(())
        }
        ControlCommand::ModelUse { name } => change_model(&shared, &name, |name| {
            anyhow::ensure!(
                mumbl_asr::model_path(name).is_file(),
                "{name} is not installed. Run mumblctl install-model {name} first."
            );
            // A model that failed to load is verified and reloaded again.
            if mumbl_asr::canonical_model_name(&lock(&shared.config).model) == name
                && !shared.model_load_failed.load(Ordering::SeqCst)
            {
                return Ok(format!("Already using {name}."));
            }
            anyhow::ensure!(
                !crate::session::phase_busy(lock(&shared.machine).phase()),
                "Finish dictating, then try again."
            );
            mumbl_asr::verify_installed_model(name).map_err(|error| {
                anyhow::anyhow!("{error:#}. Or run mumblctl install-model {name} to repair it.")
            })?;
            shared.activate_model(name)?;
            // Like Use in Settings, the worker loads in the background.
            Ok(format!(
                "Switched to {name}. It is loading now; mumblctl status shows when it is ready."
            ))
        })
        .map(|text| message = Some(text)),
        ControlCommand::ModelRemove { name } => change_model(&shared, &name, |name| {
            anyhow::ensure!(
                mumbl_asr::canonical_model_name(&lock(&shared.config).model) != name,
                "{name} is in use. Switch with mumblctl model use NAME before removing it."
            );
            mumbl_asr::remove_model(name)?;
            Ok(format!("Removed {name}."))
        })
        .map(|text| message = Some(text)),
        ControlCommand::SettingsList { json } => {
            message = Some(settings_list(&lock(&shared.config), json));
            Ok(())
        }
        ControlCommand::SettingsGet { key } => lock(&shared.config)
            .setting(&key)
            .map(|value| message = Some(value.to_string()))
            .with_context(|| format!("Unknown setting {key}. mumblctl settings list shows them.")),
        ControlCommand::SettingsSet { key, value } => {
            set_setting(&shared, &key, &value).map(|text| message = Some(text))
        }
        // The onboarding teaches the shortcut on its own example text.
        ControlCommand::TransformSelection | ControlCommand::TransformField
            if shared.onboarding_active.load(Ordering::SeqCst) =>
        {
            shared.onboarding_transform.store(true, Ordering::SeqCst);
            shared.repaint();
            message = Some("Polishing the onboarding's example.".to_owned());
            Ok(())
        }
        // The overlay never takes focus, so this is the window holding the selection.
        ControlCommand::TransformSelection
            if !crate::transforms::transform_selection(
                &shared,
                mumbl_platform::focused_window(),
                true,
            ) =>
        {
            Err(anyhow::anyhow!("Already transforming text."))
        }
        ControlCommand::TransformSelection => {
            wait_for_transform(&shared, &mut message, "highlighted text")
        }
        ControlCommand::TransformField
            if !crate::transforms::transform_field(&shared, mumbl_platform::focused_window()) =>
        {
            Err(anyhow::anyhow!("Already transforming text."))
        }
        ControlCommand::TransformField => {
            wait_for_transform(&shared, &mut message, "focused field")
        }
    };
    let phase = lock(&shared.machine).phase();
    match result {
        Ok(()) => ControlResponse {
            ok: true,
            message: message.unwrap_or_else(|| format!("{phase:?}: {}", lock(&shared.status))),
            phase: Some(phase),
        },
        Err(error) => ControlResponse {
            ok: false,
            message: format!("{error:#}"),
            phase: Some(phase),
        },
    }
}

/// The vocabulary as CSV, shared by `mumblctl vocabulary export` and Settings.
pub(crate) fn export_vocabulary(shared: &Shared) -> Result<String> {
    // Defaults stand in for an unreadable config; don't pass them off as a backup.
    anyhow::ensure!(
        !shared.config_load_failed,
        "Fix {} and restart Mumbl before exporting the vocabulary.",
        shared.config_path.display()
    );
    Ok(mumbl_core::vocabulary_csv(
        &lock(&shared.config).vocabulary_entries(),
    ))
}

/// Merges CSV rows into the vocabulary, or imports nothing if a row is invalid.
pub(crate) fn import_vocabulary(shared: &Shared, csv: &str) -> Result<String> {
    let entries = mumbl_core::parse_vocabulary_csv(csv);
    if let Some(row) = entries
        .iter()
        .find(|v| invalid_vocabulary(&v.term, &v.sounds_like))
    {
        bail!(
            "Nothing imported: the row for {} has a comma or a control character such as a tab inside a cell.",
            row.term.escape_debug()
        )
    }
    let mut added = 0;
    shared.update_config(|c| {
        for v in &entries {
            added += usize::from(c.add_vocabulary(&v.term, &v.sounds_like));
        }
    })?;
    Ok(format!(
        "Imported {} rows: {added} new terms.",
        entries.len()
    ))
}

/// Settings splits the vocabulary at commas and line breaks.
fn invalid_vocabulary(term: &str, sounds_like: &[String]) -> bool {
    term.trim().is_empty()
        || std::iter::once(term)
            .chain(sounds_like.iter().map(String::as_str))
            .any(|w| w.contains(|c: char| c == ',' || c.is_control()))
}

/// One line per speech model, or a JSON array with `--json`. Models Settings
/// doesn't offer are listed only when installed or in use.
fn model_list(active: &str, json: bool, installed: impl Fn(&str) -> bool) -> String {
    let active = mumbl_asr::canonical_model_name(active);
    let listed = mumbl_asr::MODEL_PROFILES
        .iter()
        .map(|p| (p.name, p.label, p.approximate_size, p.multilingual));
    let unlisted = mumbl_asr::UNLISTED_MODELS
        .iter()
        .map(|&name| (name, "Whisper (CLI only)", "", true))
        .filter(|row| row.0 == active || installed(row.0));
    let rows = listed
        .chain(unlisted)
        .map(|(name, label, size, multilingual)| {
            (
                name,
                label,
                size,
                multilingual,
                installed(name),
                name == active,
            )
        });
    if json {
        let rows: Vec<_> = rows
            .map(|(name, label, size, multilingual, installed, active)| {
                serde_json::json!({
                    "name": name,
                    "label": label,
                    "size": size,
                    "multilingual": multilingual,
                    "installed": installed,
                    "active": active,
                })
            })
            .collect();
        return serde_json::Value::from(rows).to_string();
    }
    rows.map(|(name, label, size, _, installed, active)| {
        let state = match (active, installed) {
            (true, true) => "in use",
            (true, false) => "in use, not installed",
            (false, true) => "installed",
            (false, false) => "not installed",
        };
        let marker = if active { '*' } else { ' ' };
        format!("{marker} {name:<24} {label:<18} {size:>7}  {state}")
    })
    .collect::<Vec<_>>()
    .join("\n")
}

/// `key = value` per line, nested settings as `group.key`, or the settings as JSON.
fn settings_list(config: &mumbl_core::UserConfig, json: bool) -> String {
    fn flatten(prefix: &str, value: &serde_json::Value, lines: &mut Vec<String>) {
        match value.as_object() {
            // A map keyed by user text, like `Node.js`, stays one value so every key is reachable.
            Some(group) if !group.keys().any(|key| key.contains('.')) => {
                for (key, value) in group {
                    let key = if prefix.is_empty() {
                        key.clone()
                    } else {
                        format!("{prefix}.{key}")
                    };
                    flatten(&key, value, lines);
                }
            }
            _ => lines.push(format!("{prefix} = {value}")),
        }
    }
    let all = serde_json::to_value(config).unwrap_or_default();
    if json {
        return serde_json::to_string_pretty(&all).unwrap_or_default();
    }
    let mut lines = Vec::new();
    flatten("", &all, &mut lines);
    lines.join("\n")
}

/// Change one setting like Settings does, including what its control does besides saving.
fn set_setting(shared: &Arc<Shared>, key: &str, value: &str) -> Result<String> {
    match key {
        "model" => bail!("Switch models with mumblctl model use NAME."),
        // Settings lists only real, non-monitor sources; a free-form name could record speaker output.
        "microphone" => bail!("Pick the microphone in Settings → Dictation."),
        // Both can delete saved transcripts, so they stay a deliberate choice in Settings.
        "keep_history" | "history_keep_for" => bail!("Change {key} in Settings → History."),
        "tap_to_toggle" => {
            bail!("Set shortcut_mode instead: hold, tap, hold_or_double_tap or double_tap_only.")
        }
        _ => {}
    }
    let next = lock(&shared.config)
        .with_setting(key, value)
        .map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        key != "sound_effect_volume" || (0.0..=1.0).contains(&next.sound_effect_volume),
        "sound_effect_volume goes from 0 to 1."
    );
    if key == "language"
        && let Some(code) = &next.language
    {
        anyhow::ensure!(
            mumbl_asr::LANGUAGES.iter().any(|(known, _)| known == code),
            "Unknown language {code}. Use a code Settings offers, such as de, or null to detect it."
        );
    }
    match key {
        "compute_device" => {
            if std::env::var("MUMBL_ASR_BACKEND").is_ok() {
                bail!("MUMBL_ASR_BACKEND overrides compute_device. Unset it first.")
            }
            if next.compute_device == lock(&shared.config).compute_device {
                return Ok(format!("{key} = {}", next.setting(key).unwrap_or_default()));
            }
            if shared.model_installing.swap(true, Ordering::SeqCst) {
                bail!("A model change is already in progress. Try again when it finishes.")
            }
            let result = shared.set_compute_device(next.compute_device);
            shared.model_installing.store(false, Ordering::SeqCst);
            result?;
        }
        // Keeps the older tap_to_toggle switch in step, as Settings does.
        "shortcut_mode" => shared.update_config(|c| c.set_shortcut_mode(next.shortcut_mode()))?,
        _ => {
            let mut failed = None;
            shared.update_config(|c| {
                let checked = c.with_setting(key, value).and_then(|next| {
                    crate::input::check_hotkeys(&next, c, crate::input::is_x11())?;
                    Ok(next)
                });
                match checked {
                    Ok(changed) => *c = changed,
                    Err(error) => failed = Some(error),
                }
            })?;
            if let Some(error) = failed {
                bail!(error)
            }
        }
    }
    shared.repaint();
    let now = lock(&shared.config).setting(key).unwrap_or_default();
    Ok(format!("{key} = {now}"))
}

/// Runs a `mumblctl model` change on a known speech model, one at a time
/// with Settings' own model changes.
fn change_model(
    shared: &Shared,
    name: &str,
    change: impl FnOnce(&'static str) -> Result<String>,
) -> Result<String> {
    let canonical = mumbl_asr::canonical_model_name(name.trim());
    let Some(known) = mumbl_asr::MODEL_PROFILES
        .iter()
        .map(|p| p.name)
        .chain(mumbl_asr::UNLISTED_MODELS.iter().copied())
        .find(|&known| known == canonical)
    else {
        bail!(
            "Unknown model {}. Run mumblctl model list to see the names.",
            name.trim()
        )
    };
    if shared.model_installing.swap(true, Ordering::SeqCst) {
        bail!("A model change is already in progress. Try again when it finishes.")
    }
    let result = change(known);
    shared.model_installing.store(false, Ordering::SeqCst);
    shared.repaint();
    result
}

fn wait_for_transform(shared: &Shared, message: &mut Option<String>, subject: &str) -> Result<()> {
    // Wait long enough for /api/show (up to 10 s), /api/chat (timeout_secs),
    // and clipboard/focus steps before giving up on a response.
    let timeout_secs = lock(&shared.config).transforms.clamped_timeout_secs();
    let max_polls = (timeout_secs + 20) * 20;
    for _ in 0..max_polls {
        if !shared.selection_busy.load(Ordering::SeqCst) {
            break;
        }
        thread::sleep(std::time::Duration::from_millis(50));
    }
    match lock(&shared.selection_note).clone() {
        Some(note) if note.failed => Err(anyhow::anyhow!(note.text)),
        Some(note) => {
            *message = Some(note.text);
            Ok(())
        }
        None => Err(anyhow::anyhow!("The {subject} is still being transformed.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;

    fn exchange(shared: Arc<Shared>, command: ControlCommand) -> ControlResponse {
        let (mut client, server) = UnixStream::pair().unwrap();
        let handler = thread::spawn(move || handle_client(server, shared));
        serde_json::to_writer(&mut client, &command).unwrap();
        client.write_all(b"\n").unwrap();
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        handler.join().unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn unknown_command_asks_for_a_restart() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let handler = thread::spawn(move || handle_client(server, Arc::new(Shared::new())));
        client
            .write_all(b"\"CommandFromANewerMumblctl\"\n")
            .unwrap();
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        handler.join().unwrap().unwrap();
        let response: ControlResponse = serde_json::from_str(&line).unwrap();
        assert!(!response.ok);
        assert!(
            response.message.contains("Restart Mumbl"),
            "{}",
            response.message
        );
    }

    #[test]
    fn a_second_instance_cannot_take_over_even_a_stale_socket() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let shared = || {
            Arc::new(Shared::from_parts(
                Default::default(),
                dir.path().join("history.jsonl"),
                Vec::new(),
                None,
                "Idle",
            ))
        };
        start_control_server(shared(), &socket).unwrap();
        // Simulate the race: the second launch sees no live socket at all.
        fs::remove_file(&socket).unwrap();
        let error = start_control_server(shared(), &socket).unwrap_err();
        assert!(error.to_string().contains("already running"), "{error}");
        assert!(!socket.exists(), "the loser must not bind a socket");
    }

    #[test]
    fn status_and_show_round_trip_over_control_socket() {
        let shared = Arc::new(Shared::new());
        let status = exchange(shared.clone(), ControlCommand::Status);
        assert!(status.ok);
        assert_eq!(status.phase, Some(mumbl_core::SessionPhase::Idle));
        let show = exchange(shared.clone(), ControlCommand::Show);
        assert!(show.ok);
        assert!(shared.show_settings_requested.load(Ordering::SeqCst));
    }

    #[test]
    fn transform_shortcut_during_the_onboarding_polishes_its_example() {
        let shared = Arc::new(Shared::new());
        shared.onboarding_active.store(true, Ordering::SeqCst);
        let response = exchange(shared.clone(), ControlCommand::TransformSelection);
        assert!(response.ok);
        assert!(shared.onboarding_transform.load(Ordering::SeqCst));
        assert!(!shared.selection_busy.load(Ordering::SeqCst));
    }

    #[test]
    fn transform_selection_over_control_socket_refuses_during_dictation() {
        let shared = Arc::new(Shared::new());
        lock(&shared.machine).start().unwrap();
        let response = exchange(shared.clone(), ControlCommand::TransformSelection);
        assert!(!response.ok);
        assert_eq!(response.message, "Finish dictating first.");
        assert!(
            lock(&shared.selection_note)
                .as_ref()
                .is_some_and(|n| n.failed)
        );
        shared.selection_busy.store(true, Ordering::SeqCst);
        let response = exchange(shared.clone(), ControlCommand::TransformSelection);
        assert_eq!(response.message, "Already transforming text.");
        let field_response = exchange(shared.clone(), ControlCommand::TransformField);
        assert!(!field_response.ok);
        assert_eq!(field_response.message, "Already transforming text.");
        shared.selection_busy.store(false, Ordering::SeqCst);
        let field_during_dictation = exchange(shared, ControlCommand::TransformField);
        assert!(!field_during_dictation.ok);
        assert_eq!(field_during_dictation.message, "Finish dictating first.");
    }

    #[test]
    fn paste_last_over_control_socket_delivers_only_an_idle_last_transcript() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD_HOME: &str = "MUMBL_PASTE_LAST_TEST_HOME";
        let Some(home) = std::env::var_os(CHILD_HOME) else {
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
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "control::tests::paste_last_over_control_socket_delivers_only_an_idle_last_transcript",
                ])
                .env(CHILD_HOME, dir.path())
                .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
                .env("XDG_SESSION_TYPE", "wayland")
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
        let home = Path::new(&home);
        let mut shared = Shared::from_parts(
            Default::default(),
            home.join("history.jsonl"),
            Vec::new(),
            None,
            "Idle",
        );
        shared.config_path = home.join("config.json");
        let shared = Arc::new(shared);

        // A fresh session has nothing to paste.
        let response = exchange(shared.clone(), ControlCommand::PasteLast);
        assert!(!response.ok);
        assert!(response.message.contains("no transcript"));

        let mut machine = lock(&shared.machine);
        let id = machine.start().unwrap();
        machine
            .transition(id, mumbl_core::SessionPhase::Finalizing)
            .unwrap();
        machine
            .transition(id, mumbl_core::SessionPhase::Transcribing)
            .unwrap();
        let result = machine
            .finish(id, "test phrase".into(), &[], &Default::default())
            .unwrap();
        drop(machine);
        shared.remember(&result, None, None, None, false);

        // Ready: normal delivery of this take has not finished yet.
        let response = exchange(shared.clone(), ControlCommand::PasteLast);
        assert_eq!(response.message, "Finish dictating first.");
        lock(&shared.machine)
            .transition(id, mumbl_core::SessionPhase::Idle)
            .unwrap();

        let response = exchange(shared.clone(), ControlCommand::PasteLast);
        assert!(response.ok, "{}", response.message);
        assert_eq!(
            fs::read_to_string(home.join("clipboard")).unwrap(),
            "Test phrase."
        );
        assert!(home.join("pasted").is_file());

        // Never paste over a dictation in progress.
        fs::remove_file(home.join("pasted")).unwrap();
        lock(&shared.machine).start().unwrap();
        let response = exchange(shared.clone(), ControlCommand::PasteLast);
        assert!(!response.ok);
        assert_eq!(response.message, "Finish dictating first.");
        shared.cancel();

        // Clearing History while a paste waits for delivery cancels it.
        let delivery = shared.begin_delivery();
        let pending = {
            let shared = shared.clone();
            thread::spawn(move || exchange(shared, ControlCommand::PasteLast))
        };
        thread::sleep(std::time::Duration::from_millis(700));
        shared.clear_history(None).unwrap();
        drop(delivery);
        let response = pending.join().unwrap();
        assert!(!response.ok);
        assert!(response.message.contains("History was cleared"));
        assert!(!home.join("pasted").exists());

        // Afterwards there is nothing left to paste.
        let response = exchange(shared.clone(), ControlCommand::PasteLast);
        assert!(!response.ok);
        assert!(response.message.contains("no transcript"));
        assert!(!home.join("pasted").exists());
    }

    #[test]
    fn vocabulary_commands_round_trip_over_control_socket() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(Shared::from_files(
            dir.path().join("config.json"),
            dir.path().join("history.jsonl"),
            None,
        ));
        let add = |term: &str, sounds_like: &[&str]| {
            exchange(
                shared.clone(),
                ControlCommand::VocabularyAdd {
                    term: term.into(),
                    sounds_like: sounds_like.iter().map(|&s| s.into()).collect(),
                },
            )
        };
        assert_eq!(add("NeMo", &["nemo"]).message, "Added NeMo.");
        assert!(add(" Kubernetes ", &[]).ok);
        assert_eq!(add("nemo", &["neemo", "NEMO"]).message, "Updated nemo.");
        for bad in [
            add("  ", &[]),
            add("A, B", &[]),
            add("A", &["b,c"]),
            add("A\rB", &[]),
            add("A", &["b\tc"]),
        ] {
            assert!(!bad.ok);
        }
        let list = exchange(shared.clone(), ControlCommand::VocabularyList);
        assert_eq!(list.message, "NeMo = nemo, neemo\nKubernetes");
        let saved: mumbl_core::UserConfig =
            serde_json::from_slice(&std::fs::read(&shared.config_path).unwrap()).unwrap();
        assert_eq!(
            saved.vocabulary_entries(),
            lock(&shared.config).vocabulary_entries()
        );

        let remove = |term: &str| {
            exchange(
                shared.clone(),
                ControlCommand::VocabularyRemove { term: term.into() },
            )
        };
        assert_eq!(remove("kubernetes").message, "Removed kubernetes.");
        let missing = remove("Kubernetes");
        assert!(!missing.ok);
        assert_eq!(missing.message, "Kubernetes is not in the vocabulary.");
        assert_eq!(lock(&shared.config).vocabulary, ["NeMo"]);

        let import = |csv: &str| {
            exchange(
                shared.clone(),
                ControlCommand::VocabularyImport { csv: csv.into() },
            )
        };
        for bad in [
            "Mumbl,mumble\nTab\tTerm\n",
            "Mumbl,mumble\nGood,\talias\n",
            "\"Acme, Inc.\"\n",
            "Good\nBad,\"one\ntwo\"\n",
        ] {
            assert!(!import(bad).ok, "{bad:?}");
        }
        assert_eq!(lock(&shared.config).vocabulary, ["NeMo"]);
        assert_eq!(
            import("nemo,knee mo\nMumbl,mumble\n").message,
            "Imported 2 rows: 1 new terms."
        );
        assert_eq!(
            exchange(shared.clone(), ControlCommand::VocabularyExport).message,
            "NeMo,nemo,neemo,knee mo\nMumbl,mumble"
        );
    }

    #[test]
    fn model_list_marks_the_installed_and_active_models() {
        let installed = |name: &str| name == "tiny.en" || name == mumbl_asr::PARAKEET_MODEL;
        let text = model_list("parakeet", false, installed);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), mumbl_asr::MODEL_PROFILES.len());
        let line = |name: &str| *lines.iter().find(|l| l[2..].starts_with(name)).unwrap();
        assert!(line(mumbl_asr::PARAKEET_MODEL).starts_with('*'));
        assert!(line(mumbl_asr::PARAKEET_MODEL).ends_with("  in use"));
        assert!(line("tiny.en").ends_with("  installed"));
        assert!(line("large-v3 ").ends_with("not installed"));
        assert!(model_list("base.en", false, installed).contains("in use, not installed"));

        let json: Vec<serde_json::Value> =
            serde_json::from_str(&model_list("tiny.en", true, installed)).unwrap();
        let tiny = json.iter().find(|m| m["name"] == "tiny.en").unwrap();
        assert_eq!(tiny["active"], true);
        assert_eq!(tiny["installed"], true);
        assert_eq!(tiny["multilingual"], false);
        assert_eq!(tiny["label"], "Whisper Tiny");
        assert_eq!(json.iter().filter(|m| m["active"] == true).count(), 1);

        // CLI-only models appear when installed or in use.
        assert!(!text.contains("small "));
        let small = model_list("small", false, |name| name == "medium");
        assert!(small.contains("* small"));
        assert!(small.contains("  medium "));
        assert!(!small.contains("  base "));
    }

    #[test]
    fn model_commands_refuse_unknown_busy_and_in_use_models() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(Shared::from_files(
            dir.path().join("config.json"),
            dir.path().join("history.jsonl"),
            None,
        ));
        let active = lock(&shared.config).model.clone();
        let run = |command| exchange(shared.clone(), command);
        for command in [
            ControlCommand::ModelUse {
                name: "silero-vad".into(),
            },
            ControlCommand::ModelRemove {
                name: "../config".into(),
            },
        ] {
            let response = run(command);
            assert!(!response.ok);
            assert!(
                response.message.starts_with("Unknown model"),
                "{}",
                response.message
            );
        }
        // The alias names the same model as the canonical name.
        lock(&shared.config).model = mumbl_asr::PARAKEET_MODEL.into();
        let in_use = run(ControlCommand::ModelRemove {
            name: "parakeet".into(),
        });
        assert!(!in_use.ok);
        assert!(in_use.message.contains("is in use"), "{}", in_use.message);

        // The gate is released after a refusal.
        assert!(!shared.model_installing.load(Ordering::SeqCst));
        lock(&shared.config).model = active;

        // A Settings change in progress blocks the CLI, and the gate stays set.
        // The target is in use too, so nothing is deleted if the gate breaks.
        lock(&shared.config).model = "small".into();
        shared.model_installing.store(true, Ordering::SeqCst);
        let busy = run(ControlCommand::ModelRemove {
            name: "small".into(),
        });
        assert!(busy.message.contains("already in progress"));
        assert!(shared.model_installing.load(Ordering::SeqCst));
        shared.model_installing.store(false, Ordering::SeqCst);
        assert!(
            run(ControlCommand::ModelRemove {
                name: "small".into(),
            })
            .message
            .contains("is in use")
        );

        let list = run(ControlCommand::ModelList { json: false });
        assert!(list.ok);
        assert!(list.message.contains("* small "), "{}", list.message);
    }

    #[test]
    fn settings_commands_read_and_change_settings_like_settings_does() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(Shared::from_files(
            dir.path().join("config.json"),
            dir.path().join("history.jsonl"),
            None,
        ));
        let run = |command| exchange(shared.clone(), command);
        let set = |key: &str, value: &str| {
            run(ControlCommand::SettingsSet {
                key: key.into(),
                value: value.into(),
            })
        };
        let list = run(ControlCommand::SettingsList { json: false });
        assert!(
            list.message.contains("\nkeep_history = false\n"),
            "{}",
            list.message
        );
        assert!(list.message.contains("text_cleanup.english = true"));
        // A dotted vocabulary term stays inside its map's one value.
        lock(&shared.config)
            .vocabulary_sounds_like
            .insert("Node.js".into(), vec!["node jay ess".into()]);
        let list = run(ControlCommand::SettingsList { json: false });
        assert!(
            list.message
                .contains(r#"vocabulary_sounds_like = {"Node.js":["node jay ess"]}"#),
            "{}",
            list.message
        );
        let json = run(ControlCommand::SettingsList { json: true });
        let parsed: serde_json::Value = serde_json::from_str(&json.message).unwrap();
        assert_eq!(parsed["indicator_position"], "bottom");

        let changed = set("indicator_position", "top");
        assert!(changed.ok, "{}", changed.message);
        assert_eq!(changed.message, r#"indicator_position = "top""#);
        let get = run(ControlCommand::SettingsGet {
            key: "indicator_position".into(),
        });
        assert_eq!(get.message, r#""top""#);
        // Saved, so a restart keeps it.
        let saved = std::fs::read_to_string(dir.path().join("config.json")).unwrap();
        assert!(saved.contains(r#""indicator_position": "top""#), "{saved}");

        assert!(set("shortcut_mode", "tap").ok);
        assert!(lock(&shared.config).tap_to_toggle);

        assert!(set("dictation_hotkey", "alt+ctrl+j").ok);
        assert!(set("raw_dictation_hotkey", "Shift+F9").ok);
        let hotkey = lock(&shared.config).dictation_hotkey;
        assert_eq!(hotkey.to_string(), "Ctrl+Alt+J");

        assert!(set("language", "de").ok);
        assert!(set("language", "null").ok);
        assert_eq!(lock(&shared.config).language, None);

        for (key, value, error) in [
            ("model", "tiny.en", "mumblctl model use"),
            ("microphone", "alsa_output.monitor", "Settings"),
            ("keep_history", "false", "Settings"),
            ("history_keep_for", "day", "Settings"),
            ("language", "xx", "Unknown language"),
            ("sound_effect_volume", "2", "from 0 to 1"),
            ("vocabulary.0", "bad,term", "Unknown setting"),
            ("tap_to_toggle", "true", "shortcut_mode"),
            ("nope", "1", "Unknown setting"),
            ("indicator_position", "sideways", "Invalid value"),
            ("vocabulary", "[]", "several values"),
            ("dictation_hotkey", "d", "needs Super or Ctrl + Alt"),
            ("dictation_hotkey", "Shift+F9", "used for"),
            ("cancel_hotkey", "Shift+F9", "used for"),
        ] {
            let refused = set(key, value);
            assert!(
                !refused.ok && refused.message.contains(error),
                "{}",
                refused.message
            );
        }
        assert!(!run(ControlCommand::SettingsGet { key: "nope".into() }).ok);
    }

    #[test]
    fn invalid_transition_returns_error_response() {
        let shared = Arc::new(Shared::new());
        let response = exchange(shared, ControlCommand::Stop);
        assert!(!response.ok);
        assert_eq!(response.phase, Some(mumbl_core::SessionPhase::Idle));
        assert!(response.message.contains("no active recording"));
    }
}
