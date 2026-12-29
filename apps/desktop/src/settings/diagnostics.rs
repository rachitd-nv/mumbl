use super::*;

struct Check {
    label: &'static str,
    value: String,
    hint: &'static str,
    ok: bool,
}

impl MumblApp {
    pub(super) fn settings_diagnostics(&mut self, ui: &mut egui::Ui, phase: SessionPhase) {
        let desktop = self.settings_cache.desktop();
        let models = self.settings_cache.models();
        let (model, source) = {
            let config = lock(&self.shared.config);
            (config.model.clone(), config.microphone.clone())
        };
        let state = models.availability(&model, &model);
        let (Some(report), Some(vad), true) =
            (&desktop.report, models.vad, state != Availability::Checking)
        else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking desktop capabilities…");
            });
            return;
        };
        let wayland = report.session_type == "wayland";
        let hold = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
        let found = state == Availability::Selected;
        let load_failed = self.shared.model_load_failed.load(Ordering::SeqCst);
        let capture = report
            .commands
            .iter()
            .any(|c| c.name == "parec" && c.available);
        let microphones = desktop.sources().len();
        let input_ok = if source.is_some() {
            desktop.device(source.as_deref()).is_some()
        } else {
            microphones > 0
        };
        let hotkey = lock(&self.shared.config).dictation_hotkey;
        let checks = [
            Check {
                label: "Automatic paste",
                ok: report.automatic_delivery.is_some(),
                value: report
                    .automatic_delivery
                    .clone()
                    .unwrap_or_else(|| "Manual copy only".into()),
                hint: if wayland {
                    "Install wl-copy and wtype, or copy from History."
                } else {
                    "Install xclip and xdotool, or copy from History."
                },
            },
            Check {
                label: "Hold to dictate",
                ok: hold && !(wayland && hotkey.is_mouse()),
                value: if !hold {
                    "Keyboard unavailable".into()
                } else if wayland && hotkey.is_mouse() {
                    format!("{} needs an X11 session", hotkey.label())
                } else if wayland {
                    format!("{} via keyboard device", hotkey.label())
                } else {
                    format!("{} via XInput2", hotkey.label())
                },
                hint: if wayland {
                    "Enable keyboard access as described in the user guide, or hold the dash."
                } else {
                    "Hold the dash. On GNOME, run mumblctl bind-gnome for a toggle shortcut."
                },
            },
            Check {
                label: "Speech model",
                ok: found && !load_failed,
                value: if found && load_failed {
                    format!("Could not load {model}")
                } else if found {
                    model
                } else {
                    format!("{model} is not installed")
                },
                hint: if found && load_failed {
                    "Use Verify / repair or choose a different model."
                } else {
                    "Download a speech model or select an installed one."
                },
            },
            Check {
                label: "Microphone",
                ok: input_ok && capture,
                value: if !capture {
                    "The parec recording command is missing".into()
                } else if input_ok {
                    format!(
                        "{microphones} {} · 16 kHz mono via parec",
                        if microphones == 1 {
                            "device"
                        } else {
                            "devices"
                        }
                    )
                } else if let Some(name) = source {
                    format!("{name} is unavailable")
                } else {
                    "No microphones detected".into()
                },
                hint: if capture {
                    "Check PulseAudio or PipeWire and select an available input."
                } else {
                    "Install the PulseAudio utilities, then refresh."
                },
            },
            Check {
                label: "Voice activity detection",
                ok: vad,
                value: if vad {
                    "Silero installed"
                } else {
                    "Silero missing"
                }
                .into(),
                hint: "Run mumblctl install-model silero-vad to trim silence.",
            },
        ];
        let paths = [
            ("Desktop", report.desktop.clone()),
            ("Session type", report.session_type.clone()),
            (
                "Runtime directory",
                report.runtime_dir.display().to_string(),
            ),
            ("Models", models.directory.display().to_string()),
            (
                "Settings file",
                self.shared.config_path.display().to_string(),
            ),
        ];
        let mut refresh = false;
        let mut copy = false;
        let mut destination = None;
        ui.horizontal(|ui| {
            let copied = self
                .settings_cache
                .recently_copied(feedback::Copied::Diagnostics);
            refresh = quiet_button(ui, "Refresh").clicked();
            copy = quiet_button(ui, if copied { "Copied" } else { "Copy diagnostics" }).clicked();
            if quiet_button(ui, "Run setup again").clicked() {
                destination = Some((SettingsPage::Setup, false));
            }
        });
        ui.add_space(16.);
        section(ui, "Capabilities");
        group(ui, |ui| {
            for (index, check) in checks.iter().enumerate() {
                if index > 0 {
                    rule(ui);
                }
                ui.add_space(6.);
                ui.horizontal(|ui| {
                    status_mark(ui, check.ok);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.;
                        ui.label(check.label);
                        ui.label(muted(&check.value).size(12.));
                        if !check.ok {
                            ui.add(egui::Label::new(muted(check.hint).size(12.)).wrap());
                            let target = match index {
                                0 => ("Open History", SettingsPage::History),
                                1 | 3 => ("Open Dictation", SettingsPage::Dictation),
                                2 => ("All models", SettingsPage::AllModels),
                                _ => ("Open Audio", SettingsPage::Audio),
                            };
                            if ui.link(target.0).clicked() {
                                destination = Some((target.1, index == 3));
                            }
                        }
                    });
                });
                ui.add_space(6.);
            }
        });
        ui.add_space(24.);
        section(ui, "Session");
        card(ui, |ui| {
            for (name, value) in &paths {
                ui.label(*name);
                ui.add(
                    egui::Label::new(muted(value).size(12.).monospace())
                        .wrap()
                        .selectable(true),
                );
            }
        });
        ui.add_space(24.);
        section(ui, "Helper commands");
        card(ui, |ui| {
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
            ui.label(muted("Highlighted commands are available. Paste uses xclip and xdotool on X11, or wl-copy and wtype on Wayland.").size(12.));
        });
        if copy {
            let mut text = format!(
                "Mumbl {}\n{} ({})\nstatus: {}\n",
                shell::build(),
                report.desktop,
                report.session_type,
                self.header_status(phase).0
            );
            if let Some((notice, _)) = *lock(&self.shared.notice) {
                text.push_str(&format!("last outcome: {notice}\n"));
            }
            for check in &checks {
                text.push_str(&format!(
                    "{} {}: {}\n",
                    if check.ok { "ok  " } else { "FAIL" },
                    check.label,
                    check.value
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
                models.directory.display(),
                self.shared.config_path.display()
            ));
            self.copy_in_settings(text, feedback::Copied::Diagnostics);
        }
        if refresh {
            self.settings_cache.refresh();
            ui.ctx().request_repaint();
        }
        if let Some((page, microphone)) = destination {
            if microphone {
                self.go_to(Destination::Microphone);
            } else {
                self.navigate(page);
            }
        }
    }
}
