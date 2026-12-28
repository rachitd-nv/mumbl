use super::*;

impl MumblApp {
    pub(crate) fn settings_audio(&mut self, ui: &mut egui::Ui) {
        section(ui, "Recording");
        group(ui, |ui| {
            let source = self.shared.recording_source();
            let current = self
                .settings_cache
                .desktop()
                .device(source.as_deref())
                .unwrap_or("See Dictation for your input device")
                .to_owned();
            control_row(ui, "Microphone", &current, 160., |ui| {
                if value_button(ui, "Microphone", "Change microphone", Icon::Chevron).clicked() {
                    self.go_to(Destination::Microphone);
                }
            });
            rule(ui);
            let mut avoid = lock(&self.shared.config).avoid_bluetooth_microphone;
            if switch_row(
                ui,
                "Avoid Bluetooth microphones",
                "With System default, record from a built-in or USB mic so headphones keep full sound.",
                &mut avoid,
            ) {
                self.edit_config(|c| c.avoid_bluetooth_microphone = avoid);
            }
            rule(ui);
            let mut cancel = lock(&self.shared.config).cancel_any_mode;
            if switch_row(
                ui,
                "Escape cancels in Hold mode",
                "Escape drops a take, even one started from the dash. Other modes always do this.",
                &mut cancel,
            ) {
                self.edit_config(|c| c.cancel_any_mode = cancel);
            }
            rule(ui);
            let x11 = self.shared.x11_input_ready.load(Ordering::SeqCst);
            let current = lock(&self.shared.config).mouse_shortcut;
            let mut next = current;
            control_row(
                ui,
                "Mouse button to dictate",
                if x11 {
                    "Works like Ctrl + Super, in the same shortcut mode."
                } else {
                    "Requires an X11 session."
                },
                170.,
                |ui| {
                    ui.add_enabled_ui(x11, |ui| {
                        let response = value_button(
                            ui,
                            "Mouse button to dictate",
                            current.label(),
                            Icon::Down,
                        );
                        picker(
                            &response,
                            190.,
                            &mut next,
                            mumbl_core::MouseShortcut::ALL.map(|m| (m, m.label())),
                        );
                    });
                },
            );
            if next != current {
                self.edit_config(|c| c.mouse_shortcut = next);
            }
            rule(ui);
            let current = lock(&self.shared.config).recording_playback;
            let mut next = current;
            control_row(
                ui,
                "Other sound while recording",
                "Music, videos and calls. Restored when you stop.",
                120.,
                |ui| {
                    let response = value_button(
                        ui,
                        "Other sound while recording",
                        current.label(),
                        Icon::Down,
                    );
                    picker(
                        &response,
                        140.,
                        &mut next,
                        mumbl_core::RecordingPlayback::ALL.map(|p| (p, p.label())),
                    );
                },
            );
            if next != current {
                self.edit_config(|c| c.recording_playback = next);
            }
            self.quieting_options(ui, current);
            rule(ui);
            control_row(ui, "Recognition timing", "", 166., |ui| {
                if value_button(ui, "Recognition timing", "Open Dictation", Icon::Chevron).clicked()
                {
                    self.go_to(Destination::Timing);
                }
            });
            rule(ui);
            let current = lock(&self.shared.config).compute_device;
            let mut next = current;
            let overridden = std::env::var("MUMBL_ASR_BACKEND").is_ok();
            let detail = if overridden {
                "MUMBL_ASR_BACKEND overrides this setting."
            } else {
                "Automatic uses an NVIDIA GPU when present."
            };
            control_row(ui, "Compute", detail, 120., |ui| {
                // One change at a time, so the last pick is the one applied.
                let busy = overridden
                    || phase_busy(lock(&self.shared.machine).phase())
                    || self.shared.model_installing.load(Ordering::SeqCst);
                let response = ui
                    .add_enabled_ui(!busy, |ui| {
                        value_button(ui, "Compute", current.label(), Icon::Down)
                    })
                    .inner;
                picker(
                    &response,
                    140.,
                    &mut next,
                    mumbl_core::ComputeDevice::ALL.map(|d| (d, d.label())),
                );
            });
            if next != current && !self.shared.model_installing.swap(true, Ordering::SeqCst) {
                let shared = self.shared.clone();
                thread::spawn(move || {
                    if let Err(error) = shared.set_compute_device(next) {
                        shared.set_error(format!("Could not change Compute. {error:#}"));
                    }
                    shared.model_installing.store(false, Ordering::SeqCst);
                    shared.repaint();
                });
            }
            rule(ui);
            let mut idle = lock(&self.shared.config).unload_idle_minutes;
            control_row(
                ui,
                "Unload when idle",
                "Frees memory. The next dictation reloads the model.",
                120.,
                |ui| {
                    let before = idle;
                    let label = match idle {
                        None | Some(0) => "Never".to_owned(),
                        Some(60) => "After 1 hour".to_owned(),
                        Some(minutes) => format!("After {minutes} min"),
                    };
                    let response = value_button(ui, "Unload when idle", &label, Icon::Down);
                    picker(
                        &response,
                        140.,
                        &mut idle,
                        [
                            (None, "Never"),
                            (Some(5), "After 5 min"),
                            (Some(15), "After 15 min"),
                            (Some(30), "After 30 min"),
                            (Some(60), "After 1 hour"),
                        ],
                    );
                    if idle != before {
                        self.edit_config(|c| c.unload_idle_minutes = idle);
                    }
                },
            );
        });
        ui.add_space(24.);
        section(ui, "Sound cues");
        group(ui, |ui| self.sound_cues(ui));
        ui.add_space(24.);
        section(ui, "Silence detection");
        group(ui, |ui| {
            let (value, detail, color) = match self.settings_cache.models().vad {
                Some(true) => (
                    "Installed",
                    "Silero trims silence. Restart Mumbl after installing it.",
                    theme::ACCENT_TEXT,
                ),
                Some(false) => (
                    "Missing",
                    "Install Silero, then restart Mumbl to use it.",
                    theme::WARN,
                ),
                None => (
                    "Checking…",
                    "Checking for Silero on this device.",
                    theme::MUTED,
                ),
            };
            control_row(ui, "Voice activity detection", detail, 88., |ui| {
                ui.label(egui::RichText::new(value).color(color).size(13.));
            });
            if self.settings_cache.models().vad == Some(false) {
                ui.horizontal_wrapped(|ui| {
                    let command = "mumblctl install-model silero-vad";
                    command_cap(ui, command);
                    self.copy_button(ui, "Copy command", command, feedback::Copied::Command);
                });
                ui.add_space(10.);
            }
        });
        ui.add_space(24.);
        section(ui, "Audio snippets");
        group(ui, |ui| {
            let mut save = lock(&self.shared.config).save_audio_snippets;
            if switch_row(
                ui,
                "Save audio snippets",
                "Keep a local WAV even if recognition fails. Cancelled recordings are discarded.",
                &mut save,
            ) {
                self.edit_config(|c| c.save_audio_snippets = save);
            }
            rule(ui);
            ui.add_space(12.);
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 8.;
                ui.label(muted("Turning this off leaves existing files on this device.").size(12.));
                self.audio_snippet_controls(ui);
            });
            ui.add_space(12.);
        });
    }

    /// How much Lower lowers, and whether headphones are left alone.
    fn quieting_options(&mut self, ui: &mut egui::Ui, mode: mumbl_core::RecordingPlayback) {
        if mode == mumbl_core::RecordingPlayback::Unchanged {
            return;
        }
        let (mut percent, mut speakers_only) = {
            let config = lock(&self.shared.config);
            (
                config.recording_duck_volume.clamp(0., 1.) * 100.,
                config.speakers_only,
            )
        };
        if mode == mumbl_core::RecordingPlayback::Lower {
            rule(ui);
            control_row(
                ui,
                "Lower to",
                "Of the volume before recording.",
                180.,
                |ui| {
                    // Save once the slider settles, not on every frame of a drag.
                    let draft = egui::Id::new("duck-volume-draft");
                    if let Some(value) = ui.data(|d| d.get_temp::<f32>(draft)) {
                        percent = value;
                    }
                    let response = ui.add(
                        egui::Slider::new(&mut percent, 0.0..=100.0)
                            .step_by(5.)
                            .suffix("%")
                            .custom_parser(|s| s.trim().trim_end_matches('%').trim().parse().ok())
                            // Typing "75" must not save 5% after the first digit.
                            .update_while_editing(false)
                            // Show a hand-edited level as is instead of snapping and saving it.
                            .clamping(egui::SliderClamping::Edits)
                            .trailing_fill(true)
                            .handle_shape(egui::style::HandleShape::Circle),
                    );
                    if response.dragged() {
                        ui.data_mut(|d| d.insert_temp(draft, percent));
                    } else if response.drag_stopped() || response.changed() {
                        ui.data_mut(|d| d.remove::<f32>(draft));
                        self.edit_config(|c| c.recording_duck_volume = percent / 100.);
                    }
                },
            );
        }
        rule(ui);
        if switch_row(
            ui,
            "Only on speakers",
            "Leave headphones alone; the microphone can't hear them.",
            &mut speakers_only,
        ) {
            self.edit_config(|c| c.speakers_only = speakers_only);
        }
    }

    fn sound_cues(&mut self, ui: &mut egui::Ui) {
        use crate::cues::Cue;
        let (mut on, mut volume, mut theme) = {
            let config = lock(&self.shared.config);
            (
                config.sound_effects,
                config.sound_effect_volume.clamp(0., 1.),
                config.sound_theme,
            )
        };
        if switch_row(
            ui,
            "Play sound cues",
            "Short tones when recording starts, stops, is cancelled or fails. Needs paplay.",
            &mut on,
        ) && self.edit_config(|c| c.sound_effects = on)
            && on
        {
            crate::cues::play(Cue::Start, theme, volume);
        }
        ui.add_enabled_ui(on, |ui| {
            rule(ui);
            control_row(ui, "Sound", "", 120., |ui| {
                let response = value_button(ui, "Sound", theme.label(), Icon::Down);
                let before = theme;
                dictation::picker(
                    &response,
                    150.,
                    &mut theme,
                    mumbl_core::SoundTheme::ALL.map(|t| (t, t.label())),
                );
                if theme != before && self.edit_config(|c| c.sound_theme = theme) {
                    crate::cues::play(Cue::Start, theme, volume);
                }
            });
            rule(ui);
            control_row(ui, "Volume", "", 180., |ui| {
                // Save and preview once the slider settles, not on every frame of a drag.
                let draft = egui::Id::new("sound-volume-draft");
                if let Some(value) = ui.data(|d| d.get_temp::<f32>(draft)) {
                    volume = value;
                }
                let response = ui.add(
                    egui::Slider::new(&mut volume, 0.0..=1.0)
                        .show_value(false)
                        .step_by(0.05)
                        .trailing_fill(true)
                        .handle_shape(egui::style::HandleShape::Circle),
                );
                if response.dragged() {
                    ui.data_mut(|d| d.insert_temp(draft, volume));
                } else if response.drag_stopped() || response.changed() {
                    ui.data_mut(|d| d.remove::<f32>(draft));
                    if self.edit_config(|c| c.sound_effect_volume = volume) {
                        crate::cues::play(Cue::Start, theme, volume);
                    }
                }
            });
        });
    }

    fn audio_snippet_controls(&mut self, ui: &mut egui::Ui) {
        let latest = lock(&self.shared.last_snippet)
            .clone()
            .map(|(_, path)| path)
            .filter(|path| path.is_file());
        let directory = self.settings_cache.desktop().snippets.clone();
        if directory.as_os_str().is_empty() {
            return;
        }
        ui.add(
            egui::Label::new(muted(directory.display().to_string()).monospace().size(12.))
                .wrap()
                .selectable(true),
        );
        if let Some(path) = &latest {
            ui.label(
                muted(format!(
                    "Latest · {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ))
                .size(12.),
            );
        } else {
            ui.label(muted("No saved audio snippet yet.").size(12.));
        }
        let folder = directory.is_dir();
        if latest.is_some() || folder {
            ui.horizontal_wrapped(|ui| {
                if let Some(path) = &latest {
                    if quiet_button(ui, "Open latest snippet").clicked() {
                        self.open_audio_path(path);
                    }
                    if quiet_button(ui, "Copy file path").clicked() {
                        self.copy_in_settings(path.display().to_string(), feedback::Copied::Path);
                    }
                }
                if folder && quiet_button(ui, "Open snippets folder").clicked() {
                    self.open_audio_path(&directory);
                }
            });
        }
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
