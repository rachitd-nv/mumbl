use super::*;
use mumbl_audio::Recorder;

impl MumblApp {
    pub(crate) fn settings_overview(&mut self, ui: &mut egui::Ui, phase: SessionPhase) {
        let recording = phase == SessionPhase::Recording;
        let processing = matches!(
            phase,
            SessionPhase::Finalizing | SessionPhase::Transcribing | SessionPhase::Transforming
        );
        let wayland = std::env::var("XDG_SESSION_TYPE").ok().as_deref() == Some("wayland");
        let hold_ready = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
        card(ui, |ui| {
            let (label, color) = phase_presentation(phase);
            ui.horizontal(|ui| {
                chip(ui, label, color);
                ui.add(egui::Label::new(muted(lock(&self.shared.status).clone())).wrap());
            });
            if recording {
                let recorder = lock(&self.shared.recorder);
                let loudness = recorder.as_ref().map(Recorder::loudness).unwrap_or(0.0);
                let elapsed = recorder
                    .as_ref()
                    .map(|recording| recording.elapsed().as_secs_f32())
                    .unwrap_or(0.0);
                drop(recorder);
                ui.add_space(8.0);
                ui.add(
                    egui::ProgressBar::new(loudness)
                        .fill(theme::ACCENT)
                        .desired_height(8.0)
                        .corner_radius(egui::CornerRadius::same(4)),
                );
                ui.label(muted(format!("Microphone level · {elapsed:.1} s")).size(12.5));
                ui.ctx().request_repaint_after(Duration::from_millis(66));
            }
            if let Some(error) = lock(&self.shared.error).clone() {
                ui.add_space(10.0);
                egui::Frame::new()
                    .fill(theme::DANGER.gamma_multiply(0.10))
                    .stroke(egui::Stroke::new(1.0, theme::DANGER.gamma_multiply(0.4)))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_top(|ui| {
                            let message_width = (ui.available_width() - 100.0).max(100.0);
                            ui.add_sized(
                                [message_width, 0.0],
                                egui::Label::new(egui::RichText::new(error).color(theme::DANGER))
                                    .wrap(),
                            );
                            if ui.small_button("Dismiss").clicked() {
                                *lock(&self.shared.error) = None;
                            }
                        });
                    });
            }
            if wayland && !hold_ready {
                ui.add_space(10.0);
                ui.add(egui::Label::new(muted(
                    "Super + Ctrl hold-to-talk needs keyboard access on Wayland. See the setup instructions in the user guide, or hold the dash until it is enabled."
                ).size(13.0)).wrap());
            }
            hairline(ui);
            ui.horizontal(|ui| {
                // One primary action. Cancel only exists while there is
                // something to cancel.
                if recording {
                    if primary_button(ui, "Stop and transcribe", true).clicked()
                        && let Err(error) = self.shared.stop_recording()
                    {
                        self.shared.set_error(format!("{error:#}"));
                    }
                    if quiet_button(ui, "Cancel").clicked() {
                        self.shared.cancel();
                    }
                } else if processing {
                    primary_button(ui, "Transcribing…", false);
                    if quiet_button(ui, "Cancel").clicked() {
                        self.shared.cancel();
                    }
                } else if primary_button(ui, "Start recording", true).clicked()
                    && let Err(error) = self.shared.start_recording()
                {
                    self.shared.set_error(format!("{error:#}"));
                }
            });
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            let transcript = lock(&self.shared.machine).last().cloned();
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Last transcript").size(16.5).strong());
                if transcript.is_some() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if quiet_button(ui, "Copy").clicked()
                            && let Err(error) = self.shared.copy_last()
                        {
                            self.shared.set_error(format!("{error:#}"));
                        }
                    });
                }
            });
            ui.add_space(4.0);
            match transcript {
                Some(transcript) => {
                    let mut cleaned = transcript.cleaned;
                    ui.add(
                        egui::TextEdit::multiline(&mut cleaned)
                            .desired_rows(5)
                            .desired_width(f32::INFINITY)
                            .interactive(false),
                    );
                    ui.collapsing(muted("Raw transcript").size(13.0), |ui| {
                        ui.add(egui::Label::new(muted(transcript.raw)).wrap());
                    });
                }
                None => {
                    ui.label(muted("Nothing transcribed yet in this session."));
                }
            }
        });
        ui.add_space(14.0);

        if lock(&self.shared.last_snippet).is_some() {
            card(ui, |ui| {
                card_title(ui, "Latest audio snippet");
                self.audio_snippet_controls(ui);
            });
            ui.add_space(14.0);
        }

        let has_dictated = lock(&self.shared.config).has_dictated;
        card(ui, |ui| {
            egui::CollapsingHeader::new(egui::RichText::new("How to dictate").size(16.5).strong())
                .default_open(!has_dictated)
                .show_unindented(ui, |ui| {
                    ui.add_space(4.0);
                    let steps = if wayland && !hold_ready {
                        [
                            "Focus the text field you want to fill.",
                            "Hold the dash at the bottom of the screen while speaking, or select Start recording above.",
                            "Release the dash or select Stop and transcribe. Mumbl copies the result; automatic paste depends on your desktop's available helpers.",
                        ]
                    } else {
                        [
                            "Focus the text field you want to fill.",
                            "Hold the chord below while speaking. Super is the Windows-logo key.",
                            "Release either key. Mumbl transcribes and pastes into the same field.",
                        ]
                    };
                    for (index, text) in steps.iter().enumerate() {
                        ui.horizontal_top(|ui| {
                            ui.add_sized(
                                egui::vec2(16.0, 20.0),
                                egui::Label::new(
                                    muted(format!("{}", index + 1)).size(13.0).strong(),
                                ),
                            );
                            ui.add(egui::Label::new(*text).wrap());
                        });
                        if index == 1 && (!wayland || hold_ready) {
                            ui.horizontal(|ui| {
                                ui.add_space(26.0);
                                key_cap(ui, "Super");
                                ui.label(muted("+"));
                                key_cap(ui, "Ctrl");
                            });
                        }
                    }
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(muted(if wayland && !hold_ready {
                        "For a keyboard toggle on GNOME, run mumblctl bind-gnome once. Automatic paste never presses Enter."
                    } else {
                        "You can also press and hold the dash at the bottom of the screen while you talk. Automatic paste never presses Enter."
                    }).size(13.0)).wrap());
                });
        });
    }
}
