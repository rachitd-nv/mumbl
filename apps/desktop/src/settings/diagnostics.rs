use super::*;

impl MumblApp {
    pub(crate) fn settings_diagnostics(&mut self, ui: &mut egui::Ui) {
        let Some(report) = self.settings_cache.report.clone() else {
            return;
        };
        let hold_to_talk = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
        let vad = mumbl_asr::installed_vad_model().is_some();
        let model = lock(&self.shared.config).model.clone();
        let model_installed = mumbl_asr::model_path(&model).is_file();
        let microphones = self.settings_cache.sources.len();
        let status = lock(&self.shared.status).clone();

        // (ok, name, value, hint on failure)
        let capabilities: Vec<(bool, &str, String, &str)> = vec![
            (
                report.automatic_delivery.is_some(),
                "Automatic paste",
                report
                    .automatic_delivery
                    .clone()
                    .unwrap_or_else(|| "unavailable".to_owned()),
                if report.session_type == "wayland" {
                    "Install wl-copy and wtype, or use manual copy."
                } else {
                    "Install xclip and xdotool."
                },
            ),
            (
                hold_to_talk,
                "Hold-to-talk chord",
                if hold_to_talk {
                    if report.session_type == "wayland" {
                        "Super + Ctrl via keyboard device".to_owned()
                    } else {
                        "Super + Ctrl via XInput2".to_owned()
                    }
                } else if report.session_type == "wayland" {
                    "keyboard access not enabled".to_owned()
                } else {
                    "unavailable".to_owned()
                },
                if report.session_type == "wayland" {
                    "See the user guide to enable keyboard access, or use the dash."
                } else {
                    "Use the dash or Overview controls. On GNOME, run `mumblctl bind-gnome` for a toggle shortcut."
                },
            ),
            (
                model_installed,
                "Recognition model",
                if model_installed {
                    model.clone()
                } else {
                    format!("{model} is not installed")
                },
                "Download a model on the Model page.",
            ),
            (
                microphones > 0,
                "Microphone",
                format!(
                    "{microphones} device{} · 16 kHz mono via parec",
                    if microphones == 1 { "" } else { "s" }
                ),
                "Check that PulseAudio or PipeWire is running.",
            ),
            (
                vad,
                "Voice activity detection",
                if vad {
                    "Silero installed".to_owned()
                } else {
                    "not installed".to_owned()
                },
                "Installed with any speech model. Retry with `mumblctl install-model silero-vad`.",
            ),
        ];

        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Capabilities")
                        .size(15.5)
                        .family(crate::fonts::semibold()),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if quiet_button(ui, "Copy diagnostics").clicked() {
                        let mut text = format!(
                            "Mumbl {}\n{} ({})\nstatus: {}\n",
                            env!("MUMBL_BUILD"),
                            report.desktop,
                            report.session_type,
                            status
                        );
                        for (ok, name, value, _) in &capabilities {
                            text.push_str(&format!(
                                "{} {}: {}\n",
                                if *ok { "ok  " } else { "FAIL" },
                                name,
                                value
                            ));
                        }
                        for command in &report.commands {
                            text.push_str(&format!(
                                "{} {}\n",
                                if command.available { "ok  " } else { "miss" },
                                command.name
                            ));
                        }
                        text.push_str(&format!(
                            "runtime: {}\nmodels: {}\nconfig: {}\n",
                            report.runtime_dir.display(),
                            mumbl_platform::model_dir().display(),
                            mumbl_platform::config_path().display()
                        ));
                        match mumbl_platform::copy_text(&text) {
                            Ok(()) => self.shared.set_status("Diagnostics copied."),
                            Err(error) => self.shared.set_error(format!("{error:#}")),
                        }
                    }
                    if quiet_button(ui, "Refresh").clicked() {
                        self.settings_cache.refresh();
                    }
                });
            });
            ui.add_space(6.0);
            for (index, (ok, name, value, hint)) in capabilities.iter().enumerate() {
                if index > 0 {
                    ui.add_space(6.0);
                }
                ui.horizontal(|ui| {
                    status_mark(ui, *ok);
                    ui.label(*name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(muted(value).size(13.0)).truncate());
                    });
                });
                if !ok {
                    ui.horizontal(|ui| {
                        ui.add_space(28.0);
                        ui.add(egui::Label::new(muted(*hint).size(12.5)).wrap());
                    });
                }
            }
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Session");
            let rows = [
                ("Desktop", report.desktop.clone()),
                ("Session type", report.session_type.clone()),
                (
                    "Runtime directory",
                    report.runtime_dir.display().to_string(),
                ),
                ("Models", mumbl_platform::model_dir().display().to_string()),
                (
                    "Settings file",
                    mumbl_platform::config_path().display().to_string(),
                ),
            ];
            for (index, (name, value)) in rows.iter().enumerate() {
                if index > 0 {
                    ui.add_space(4.0);
                }
                ui.horizontal(|ui| {
                    ui.label(muted(*name).size(13.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(value).monospace().size(12.5))
                                .truncate(),
                        );
                    });
                });
            }
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Helper commands");
            ui.horizontal_wrapped(|ui| {
                for command in &report.commands {
                    chip(
                        ui,
                        &command.name,
                        if command.available {
                            theme::ACCENT_TEXT
                        } else {
                            theme::MUTED
                        },
                    );
                }
            });
            ui.add_space(4.0);
            ui.label(muted("Highlighted commands were found on PATH. xclip and xdotool drive paste on X11; wl-copy and wtype on Wayland.").size(12.5));
        });
    }
}
