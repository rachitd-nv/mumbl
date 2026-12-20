use super::*;
use crate::session::Shared;
use anyhow::Context as _;
use egui::Ui;
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum CsvAction {
    Import,
    Export,
}

/// Asks zenity, then kdialog, for a CSV path. `None` means cancelled.
fn choose_csv(action: CsvAction) -> anyhow::Result<Option<PathBuf>> {
    let home = std::env::var("HOME")
        .ok()
        .filter(|home| !home.is_empty())
        .unwrap_or_else(|| ".".into());
    let save = format!("{home}/mumbl-vocabulary.csv");
    let mut command = if mumbl_platform::command_exists("zenity") {
        let mut command = Command::new("zenity");
        command.args([
            "--file-selection",
            "--file-filter=CSV files | *.csv",
            "--file-filter=All files | *",
        ]);
        if action == CsvAction::Export {
            command.args(["--save", "--confirm-overwrite"]);
            command.arg(format!("--filename={save}"));
        }
        command
    } else if mumbl_platform::command_exists("kdialog") {
        let mut command = Command::new("kdialog");
        match action {
            CsvAction::Import => command.args(["--getopenfilename", &home, "*.csv"]),
            CsvAction::Export => command.args(["--getsavefilename", &save, "*.csv"]),
        };
        command
    } else {
        anyhow::bail!(
            "Install zenity or kdialog to choose a file, or use mumblctl vocabulary import and export."
        )
    };
    let output = command.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Both tools exit with 1 when the dialog is cancelled, but zenity also
    // does when it can't reach the display.
    if output.status.code() == Some(1) && !stderr.to_lowercase().contains("display") {
        return Ok(None);
    }
    anyhow::ensure!(
        output.status.success(),
        "The file chooser failed: {}",
        stderr.trim()
    );
    let path = String::from_utf8(output.stdout)?;
    // Strip only the delimiter; a file name may itself end in a newline.
    let path = path.strip_suffix('\n').unwrap_or(&path);
    anyhow::ensure!(!path.is_empty(), "no file was chosen");
    Ok(Some(PathBuf::from(path)))
}

/// Imports from or exports to `path`, returning the message to show.
pub(super) fn transfer_csv(
    shared: &Shared,
    action: CsvAction,
    path: &Path,
) -> anyhow::Result<String> {
    match action {
        CsvAction::Import => {
            let read = || -> anyhow::Result<String> {
                // A named pipe or device could block the import forever.
                anyhow::ensure!(std::fs::metadata(path)?.is_file(), "not a regular file");
                Ok(std::fs::read_to_string(path)?)
            };
            let csv = read().with_context(|| format!("Could not read {}", path.display()))?;
            crate::control::import_vocabulary(shared, &csv)
        }
        CsvAction::Export => {
            let csv = crate::control::export_vocabulary(shared)?;
            // Write through a symlink to its target, not over the link.
            let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
            let path = target.as_path();
            // Replace an older backup only once the new one is fully written.
            let write = || -> anyhow::Result<()> {
                let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
                let mut file = tempfile::NamedTempFile::new_in(dir.unwrap_or(Path::new(".")))?;
                std::io::Write::write_all(&mut file, (csv + "\n").as_bytes())?;
                file.as_file().sync_all()?;
                file.persist(path)?;
                Ok(())
            };
            write().with_context(|| format!("Could not write {}", path.display()))?;
            Ok(format!("Exported to {}.", path.display()))
        }
    }
}

impl MumblApp {
    pub(super) fn flush_vocabulary(&mut self) {
        let Some(draft) = self.vocabulary_draft.as_ref() else {
            return;
        };
        // A valid existing term may contain a comma. Opening Output alone
        // must not turn that term into two entries.
        if *draft == lock(&self.shared.config).vocabulary.join("\n") {
            self.vocabulary_draft = None;
            return;
        }
        let terms: Vec<String> = draft
            .split(['\n', ','])
            .map(str::trim)
            .filter(|term| !term.is_empty())
            .map(str::to_owned)
            .collect();
        if lock(&self.shared.config).vocabulary != terms
            && let Err(error) = self.shared.update_config(|c| {
                // Spellings follow their term, even if only its case changed,
                // and go with a removed one.
                for (old, aliases) in std::mem::take(&mut c.vocabulary_sounds_like) {
                    let old = old.to_lowercase();
                    if let Some(term) = terms.iter().find(|t| t.to_lowercase() == old) {
                        c.vocabulary_sounds_like
                            .entry(term.clone())
                            .or_default()
                            .extend(aliases);
                    }
                }
                c.vocabulary = terms;
            })
        {
            self.shared
                .set_error(format!("Could not save vocabulary. {error:#}"));
            return;
        }
        self.vocabulary_draft = None;
    }

    fn start_csv(&mut self, action: CsvAction) {
        // Export what is on screen, and let an import merge into it.
        self.flush_vocabulary();
        self.settings_cache.vocabulary_file_done = None;
        if self.vocabulary_draft.is_some() {
            // Saving failed and the error is shown; don't act on stale terms.
            return;
        }
        if action == CsvAction::Export
            && let Err(error) = crate::control::export_vocabulary(&self.shared)
        {
            self.shared.set_error(format!("{error:#}"));
            return;
        }
        let shared = self.shared.clone();
        let (tx, rx) = mpsc::channel();
        self.settings_cache.vocabulary_file = Some(rx);
        std::thread::spawn(move || {
            let result = choose_csv(action)
                .and_then(|path| path.map(|p| transfer_csv(&shared, action, &p)).transpose());
            let message = match result {
                Ok(message) => message,
                Err(error) => {
                    let verb = match action {
                        CsvAction::Import => "import",
                        CsvAction::Export => "export",
                    };
                    shared.set_error(format!("Could not {verb} the vocabulary. {error:#}"));
                    None
                }
            };
            let _ = tx.send(message);
            shared.repaint();
        });
    }

    fn csv_buttons(&mut self, ui: &mut Ui) {
        if let Some(rx) = &self.settings_cache.vocabulary_file {
            match rx.try_recv() {
                Ok(message) => {
                    self.settings_cache.vocabulary_file = None;
                    self.settings_cache.vocabulary_file_done = message;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.settings_cache.vocabulary_file = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let waiting = self.settings_cache.vocabulary_file.is_some();
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!waiting, |ui| {
                if quiet_button(ui, "Import CSV…").clicked() {
                    self.start_csv(CsvAction::Import);
                }
                if quiet_button(ui, "Export CSV…").clicked() {
                    self.start_csv(CsvAction::Export);
                }
            });
            if let Some(message) = &self.settings_cache.vocabulary_file_done {
                ui.label(muted(message.as_str()).size(12.));
            }
        });
    }

    pub(super) fn settings_output(&mut self, ui: &mut Ui) {
        let mut options = lock(&self.shared.config).text_cleanup.clone();
        section(ui, "Text cleanup");
        let mut changed = false;
        group(ui, |ui| {
            changed |= switch_row(
                ui,
                "Smart punctuation",
                "Format sentences and spacing while keeping line breaks.",
                &mut options.smart_punctuation,
            );
            rule(ui);
            changed |= switch_row(
                ui,
                "English cleanup",
                "Apply the English rules below in addition to punctuation.",
                &mut options.english,
            );
            ui.add_enabled_ui(options.english, |ui| {
                rule(ui);
                changed |= switch_row(
                    ui,
                    "Remove fillers",
                    "Remove pauses like “um” and “uh”.",
                    &mut options.remove_fillers,
                );
                rule(ui);
                changed |= switch_row(
                    ui,
                    "Spoken commands",
                    "Say “new line”, “comma” or “scratch that”. Say “literal” to keep the words.",
                    &mut options.spoken_commands,
                );
                rule(ui);
                ui.add_enabled_ui(options.spoken_commands, |ui| {
                    changed |= switch_row(
                        ui,
                        "Spoken clipboard splice",
                        "Say “my clipboard” to insert clipboard text in quotes (saved to History if enabled and sent to local Ollama if transforms run). Say “literal my clipboard” to keep the words. Off by default.",
                        &mut options.spoken_clipboard_splice,
                    );
                });
                rule(ui);
                changed |= switch_row(
                    ui,
                    "Self-corrections",
                    "Turn “Tuesday, I mean Wednesday” into “Wednesday”.",
                    &mut options.self_corrections,
                );
                rule(ui);
                changed |= switch_row(
                    ui,
                    "Numbers and dates",
                    "Format times, dates, addresses and quantities.",
                    &mut options.normalize_numbers_dates,
                );
                rule(ui);
                ui.add_enabled_ui(options.normalize_numbers_dates, |ui| {
                    changed |= switch_row(
                        ui,
                        "Always use digits",
                        "Write “one” as 1, except in phrases like “no one”.",
                        &mut options.numbers_as_digits,
                    );
                });
            });
        });
        if changed {
            self.edit_config(|c| c.text_cleanup = options);
        }
        ui.add_space(24.);
        section(ui, "Vocabulary");
        card(ui, |ui| {
            ui.label(
                muted("Add names and specialist terms, one per line or separated by commas.")
                    .size(12.),
            );
            // Keep a draft only once edited, so a `mumblctl vocabulary`
            // change shows here and an unedited page never writes it back.
            let (mut text, spellings) = {
                let config = lock(&self.shared.config);
                let spellings: Vec<String> = config
                    .vocabulary_entries()
                    .into_iter()
                    .filter(|v| !v.sounds_like.is_empty())
                    .map(|v| format!("{} ← {}", v.term, v.sounds_like.join(", ")))
                    .collect();
                let text = self
                    .vocabulary_draft
                    .clone()
                    .unwrap_or_else(|| config.vocabulary.join("\n"));
                (text, spellings)
            };
            // An edit made while an import runs would overwrite the import.
            let response = ui.add_enabled(
                self.settings_cache.vocabulary_file.is_none(),
                egui::TextEdit::multiline(&mut text)
                    .id(egui::Id::new("settings-vocabulary"))
                    .hint_text("Kubernetes\nNeMo\nMumbl")
                    .desired_rows(4)
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(10, 8)),
            );
            if response.changed() {
                self.vocabulary_draft = Some(text);
            }
            if response.lost_focus() {
                self.flush_vocabulary();
            }
            self.csv_buttons(ui);
            if !spellings.is_empty() {
                ui.label(
                    muted(format!(
                        "Misheard spellings, set with mumblctl vocabulary: {}",
                        spellings.join("; ")
                    ))
                    .size(12.),
                );
            }
            let (mut context, parakeet) = {
                let config = lock(&self.shared.config);
                (
                    config.screen_context,
                    config.model == mumbl_asr::PARAKEET_MODEL,
                )
            };
            if parakeet {
                ui.add_enabled_ui(false, |ui| {
                    switch_row(
                        ui,
                        "Use screen context",
                        "Available with Whisper. Parakeet uses your vocabulary only.",
                        &mut false,
                    );
                });
                return;
            }
            if switch_row(
                ui,
                "Use screen context",
                "Use the window title and selected text to recognise names. Read locally when recording starts. Off by default.",
                &mut context,
            ) {
                self.edit_config(|c| c.screen_context = context);
            }
        });
        ui.add_space(24.);
        section(ui, "App styles");
        card(ui, |ui| self.app_styles(ui));
        ui.add_space(24.);
        section(ui, "Dictation signature");
        card(ui, |ui| {
            ui.label(
                muted(
                    "Optional short note appended to dictated text. Leave blank for none. Skipped in terminals and Raw apps.",
                )
                .size(12.),
            );
            let mut signature = lock(&self.shared.config).dictation_signature.clone();
            let before = signature.clone();
            text_field(
                ui,
                &mut signature,
                "e.g. — Dictated with Mumbl",
                ui.available_width(),
            );
            if signature != before {
                self.edit_config(|c| c.dictation_signature = signature);
            }
        });
        ui.add_space(24.);
        section(ui, "Clipboard");
        group(ui, |ui| {
            let mut keep = lock(&self.shared.config).keep_on_clipboard;
            if switch_row(
                ui,
                "Keep on clipboard",
                "Leave dictated text on the clipboard after it is pasted. Off puts back what you had copied.",
                &mut keep,
            ) {
                self.edit_config(|c| c.keep_on_clipboard = keep);
            }
        });
        ui.add_space(24.);
        section(ui, "Phrase replacements");
        card(ui, |ui| self.phrase_rules(ui));
        ui.add_space(24.);
        section(ui, "Try it");
        card(ui, |ui| self.try_cleanup(ui));
    }

    /// Previews cleanup and replacements locally; never transforms, saves or copies.
    fn try_cleanup(&mut self, ui: &mut Ui) {
        ui.label(
            muted("Type a sentence the way you would say it, such as “um see you tuesday I mean wednesday”, to preview a new dictation.")
                .size(12.),
        );
        let compact = ui.available_width() < 390.;
        let hint = "Sample sentence";
        if compact {
            text_field(ui, &mut self.try_input, hint, ui.available_width());
        }
        ui.horizontal(|ui| {
            if !compact {
                text_field(ui, &mut self.try_input, hint, ui.available_width() - 96.);
            }
            let response = value_button(ui, "Preview style", self.try_style.label(), Icon::Down);
            dictation::picker(
                &response,
                150.,
                &mut self.try_style,
                mumbl_core::AppStyle::ALL.map(|style| (style, style.label())),
            );
        });
        if self.try_input.trim().is_empty() {
            return;
        }
        let (preview, transforms) = {
            let config = lock(&self.shared.config);
            (
                cleanup_preview(&config, self.try_style, &self.try_input),
                config.transforms.enabled && config.transforms.auto_apply,
            )
        };
        rule(ui);
        let text = preview.trim_end_matches(['\n', '\r']);
        if preview.is_empty() {
            ui.label(muted("Nothing would be inserted.").size(13.));
        } else if !text.is_empty() {
            ui.label(egui::RichText::new(text).size(13.));
        }
        // A spoken "new line" is invisible as a trailing label line.
        if text.len() != preview.len() {
            ui.label(muted("Then a line break.").size(12.));
        }
        if transforms {
            ui.label(muted("Transforms then rewrite this before it is inserted.").size(12.));
        }
    }

    fn app_styles(&mut self, ui: &mut Ui) {
        ui.label(muted("Chat drops the final period. Raw skips automatic capitals and periods. Other apps use Prose. App detection requires X11.").size(12.));
        let last = lock(&self.shared.last_app).clone();
        let compact = ui.available_width() < 390.;
        if compact {
            text_field(ui, &mut self.profile_app, "App name", ui.available_width());
        }
        ui.horizontal(|ui| {
            if !compact {
                text_field(
                    ui,
                    &mut self.profile_app,
                    "App name",
                    ui.available_width() - 138.,
                );
            }
            let response = value_button(ui, "App style", self.profile_style.label(), Icon::Down);
            dictation::picker(
                &response,
                150.,
                &mut self.profile_style,
                mumbl_core::AppStyle::ALL.map(|style| (style, style.label())),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if primary_button(ui, "Add", !self.profile_app.trim().is_empty()).clicked() {
                    let app = self.profile_app.trim().to_owned();
                    if self.edit_config(|c| {
                        c.app_profiles.retain(|p| !p.app.eq_ignore_ascii_case(&app));
                        c.app_profiles.push(mumbl_core::AppProfile {
                            app,
                            style: self.profile_style,
                        });
                    }) {
                        self.profile_app.clear();
                    }
                }
            });
        });
        if let Some(last) = last.filter(|_| self.profile_app.is_empty())
            && ui
                .add(
                    egui::Button::new(muted(format!("Use last dictated app · {last}")).size(13.))
                        .wrap()
                        .frame(false),
                )
                .clicked()
        {
            self.profile_app = last;
        }
        let profiles = lock(&self.shared.config).app_profiles.clone();
        for (index, profile) in profiles.iter().enumerate() {
            rule(ui);
            let remove = ui
                .push_id(index, |ui| {
                    control_row(ui, &profile.app, profile.style.label(), 76., |ui| {
                        subtle_button(ui, "Remove").clicked()
                    })
                })
                .inner;
            if remove {
                self.edit_config(|c| {
                    c.app_profiles.remove(index);
                });
                break;
            }
        }
    }

    fn phrase_rules(&mut self, ui: &mut Ui) {
        ui.label(muted("Rules run in order. Leave the replacement blank to remove a phrase. The raw transcript stays available in History.").size(12.));
        let width = ui.available_width();
        if width < 400. {
            text_field(ui, &mut self.replacement_from, "Heard phrase", width);
            text_field(ui, &mut self.replacement_to, "Replace with", width);
        } else {
            ui.horizontal(|ui| {
                let half = (width - ui.spacing().item_spacing.x) / 2.;
                text_field(ui, &mut self.replacement_from, "Heard phrase", half);
                text_field(ui, &mut self.replacement_to, "Replace with", half);
            });
        }
        ui.horizontal(|ui| {
            switch(ui, "Whole words only", &mut self.replacement_whole_word);
            ui.label("Whole words only");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if primary_button(ui, "Add", !self.replacement_from.trim().is_empty()).clicked()
                    && self.edit_config(|c| {
                        c.replacements.push(mumbl_core::Replacement {
                            from: self.replacement_from.clone(),
                            to: self.replacement_to.clone(),
                            whole_word: self.replacement_whole_word,
                        })
                    })
                {
                    self.replacement_from.clear();
                    self.replacement_to.clear();
                }
            });
        });
        let rules = lock(&self.shared.config).replacements.clone();
        if rules.is_empty() {
            ui.label(muted("No replacements yet.").size(12.));
        }
        for (index, rule_data) in rules.iter().enumerate() {
            rule(ui);
            let target = if rule_data.to.is_empty() {
                "Delete phrase"
            } else {
                &rule_data.to
            };
            let where_ = if rule_data.whole_word {
                "Whole words"
            } else {
                "Anywhere"
            };
            let remove = ui
                .push_id(index, |ui| {
                    control_row(
                        ui,
                        &rule_data.from,
                        &format!("{target} · {where_}"),
                        76.,
                        |ui| subtle_button(ui, "Remove").clicked(),
                    )
                })
                .inner;
            if remove {
                self.edit_config(|c| {
                    c.replacements.remove(index);
                });
                break;
            }
        }
    }
}

/// The text a dictation of `input` would insert into an app with `style`.
pub(super) fn cleanup_preview(
    config: &mumbl_core::UserConfig,
    style: mumbl_core::AppStyle,
    input: &str,
) -> String {
    let mut options = style.options(&config.text_cleanup);
    options.vocabulary = config.vocabulary.clone();
    options.sounds_like = config.sounds_like_replacements();
    style.finish(mumbl_core::clean_text_with_options(
        input,
        &config.replacements,
        &options,
    ))
}
