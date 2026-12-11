use super::*;

impl MumblApp {
    pub(crate) fn settings_audio(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_title(ui, "Microphone");
            let sources = self.settings_cache.sources.clone();
            let current = lock(&self.shared.config).microphone.clone();
            let mut next = current.clone();
            let default_label = self
                .settings_cache
                .default_source
                .as_deref()
                .and_then(|name| sources.iter().find(|source| source.name == name))
                .map(|source| format!("System default · {}", source.description))
                .unwrap_or_else(|| "System default".to_owned());
            let selected_label = current
                .as_deref()
                .and_then(|name| sources.iter().find(|source| source.name == name))
                .map(|source| source.description.clone())
                .unwrap_or_else(|| default_label.clone());
            ui.label("Input device");
            ui.add_space(2.0);
            // Full width: device names differ only in their tail, so nothing
            // may be truncated here.
            egui::ComboBox::from_id_salt("microphone")
                .selected_text(selected_label)
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut next, None, &default_label);
                    for source in &sources {
                        ui.selectable_value(
                            &mut next,
                            Some(source.name.clone()),
                            &source.description,
                        );
                    }
                });
            if next != current {
                let mut config = lock(&self.shared.config);
                config.microphone = next;
                let snapshot = config.clone();
                drop(config);
                self.save_config_or_report(&snapshot);
            }
            ui.add_space(4.0);
            ui.label(
                muted(format!(
                    "{} microphone{} detected. Following the system default means Mumbl switches when you plug in a headset.",
                    sources.len(),
                    if sources.len() == 1 { "" } else { "s" }
                ))
                .size(12.5),
            );
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Audio snippets");
            let mut config = lock(&self.shared.config).clone();
            if setting_row(
                ui,
                "Save audio snippets",
                "Keep a local WAV of each completed dictation, even if recognition fails. Applies to new recordings; cancelled recordings are discarded.",
                |ui| toggle(ui, &mut config.save_audio_snippets),
            ) {
                *lock(&self.shared.config) = config.clone();
                self.save_config_or_report(&config);
            }
            ui.add(egui::Label::new(muted("Saved audio stays on this device until you delete or share it. Turning this off does not delete existing snippets.").size(13.0)).wrap());
            self.audio_snippet_controls(ui);
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Recognition timing");
            let mut config = lock(&self.shared.config).clone();
            let changed = setting_row(
                ui,
                "Transcribe while recording",
                "Finished phrases are recognised during natural pauses, so only the last phrase is left to process when you release.",
                |ui| toggle(ui, &mut config.streaming),
            );
            if changed {
                *lock(&self.shared.config) = config.clone();
                self.save_config_or_report(&config);
            }
            hairline(ui);
            let vad = mumbl_asr::installed_vad_model().is_some();
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Voice activity detection").size(14.5));
                if vad {
                    chip(ui, "Installed", theme::ACCENT_TEXT);
                } else {
                    chip(ui, "Not installed", theme::WARN);
                }
            });
            ui.add(
                egui::Label::new(
                    muted(if vad {
                        "Silero trims leading and trailing silence and returns nothing for silent recordings."
                    } else {
                        "Silero comes with any speech model but is missing; its download may have failed. Install it to trim silence and avoid phantom phrases."
                    })
                    .size(13.0),
                )
                .wrap(),
            );
            if !vad {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(muted("Run").size(13.0));
                    let command = "mumblctl install-model silero-vad";
                    command_cap(ui, command);
                    if ui.small_button("Copy").clicked() {
                        ui.ctx().copy_text(command.to_owned());
                    }
                });
            }
        });
    }

    pub(crate) fn audio_snippet_controls(&self, ui: &mut egui::Ui) {
        let latest = lock(&self.shared.last_snippet)
            .clone()
            .map(|(_, path)| path)
            .filter(|path| path.is_file());
        let directory = mumbl_platform::snippets_dir();
        ui.add_space(6.0);
        ui.add(egui::Label::new(muted(directory.display().to_string()).size(12.0)).wrap());
        if let Some(path) = latest.as_ref() {
            ui.add(
                egui::Label::new(muted(format!(
                    "Latest: {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                )))
                .wrap(),
            );
        } else {
            ui.label(muted("No saved audio snippet yet."));
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(latest.is_some(), egui::Button::new("Open latest snippet"))
                .clicked()
            {
                self.open_audio_path(latest.as_ref().unwrap());
            }
            if ui
                .add_enabled(latest.is_some(), egui::Button::new("Copy file path"))
                .clicked()
            {
                ui.ctx()
                    .copy_text(latest.as_ref().unwrap().display().to_string());
            }
            if ui
                .add_enabled(
                    directory.is_dir(),
                    egui::Button::new("Open snippets folder"),
                )
                .clicked()
            {
                self.open_audio_path(&directory);
            }
        });
    }

    fn open_audio_path(&self, path: &std::path::Path) {
        match std::process::Command::new("xdg-open")
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                let shared = self.shared.clone();
                std::thread::spawn(move || {
                    match child.wait() {
                        Ok(status) if status.success() => {},
                        _ => shared.set_error("Could not open the audio snippet or folder. Use Copy file path to locate it manually."),
                    }
                });
            }
            Err(error) => self
                .shared
                .set_error(format!("Could not open audio snippets: {error}")),
        }
    }
}
