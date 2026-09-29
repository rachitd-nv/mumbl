use super::*;
use mumbl_audio::Recorder;

impl MumblApp {
    pub(crate) fn settings_overview(&mut self, ui: &mut egui::Ui, phase: SessionPhase) {
        let recording = phase == SessionPhase::Recording;
        let wayland = std::env::var("XDG_SESSION_TYPE").ok().as_deref() == Some("wayland");
        let hold_ready = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
        if recording {
            let recorder = lock(&self.shared.recorder);
            let loudness = recorder.as_ref().map(Recorder::loudness).unwrap_or(0.0);
            drop(recorder);
            ui.add(
                egui::ProgressBar::new(loudness)
                    .fill(theme::ACCENT)
                    .desired_height(6.0)
                    .corner_radius(egui::CornerRadius::same(3)),
            );
            ui.add_space(12.0);
            ui.ctx().request_repaint_after(Duration::from_millis(66));
        }
        if let Some(error) = lock(&self.shared.error).clone() {
            egui::Frame::new()
                .fill(theme::DANGER.gamma_multiply(0.10))
                .stroke(egui::Stroke::new(1.0, theme::DANGER.gamma_multiply(0.4)))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(14, 10))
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
            ui.add_space(14.0);
        }

        self.history_card(ui);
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
                .default_open(!has_dictated || lock(&self.shared.history).is_empty())
                .show_unindented(ui, |ui| {
                    ui.add_space(4.0);
                    if wayland && !hold_ready {
                        ui.add(egui::Label::new(muted(
                            "Super + Ctrl hold-to-talk needs keyboard access on Wayland. See the setup instructions in the user guide, or hold the dash until it is enabled."
                        ).size(13.0)).wrap());
                        ui.add_space(6.0);
                    }
                    let steps = if wayland && !hold_ready {
                        [
                            "Focus the text field you want to fill.",
                            "Hold the dash at the bottom of the screen while speaking.",
                            "Release the dash. Mumbl copies the result; automatic paste depends on your desktop's available helpers.",
                        ]
                    } else {
                        [
                            "Focus the text field you want to fill.",
                            "Hold the chord below while speaking. Super is the Windows-logo key.",
                            "Release either key. Mumbl transcribes and attempts to paste into the same field.",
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

impl MumblApp {
    /// Phase chip and latest status for the page header; Cancel appears only
    /// while there is something to cancel.
    pub(crate) fn status_badge(&mut self, ui: &mut egui::Ui, phase: SessionPhase) {
        let busy = matches!(
            phase,
            SessionPhase::Recording
                | SessionPhase::Finalizing
                | SessionPhase::Transcribing
                | SessionPhase::Transforming
        );
        let (label, color) = phase_presentation(phase);
        let detail = if phase == SessionPhase::Recording {
            let elapsed = lock(&self.shared.recorder)
                .as_ref()
                .map_or(0.0, |r| r.elapsed().as_secs_f32());
            format!("{elapsed:.1} s")
        } else {
            lock(&self.shared.status).clone()
        };
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            chip(ui, label, color);
            let width = (ui.available_width() - if busy { 90.0 } else { 0.0 }).max(60.0);
            ui.add_sized(
                [width.min(320.0), 20.0],
                egui::Label::new(muted(detail).size(13.0)).truncate(),
            );
            if busy && ui.small_button("Cancel").clicked() {
                self.shared.cancel();
            }
        });
    }

    fn history_card(&mut self, ui: &mut egui::Ui) {
        let history = lock(&self.shared.history).clone();
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Transcripts").size(16.5).strong());
                if !history.is_empty() {
                    ui.label(muted(history.len().to_string()).size(13.0));
                }
                if history.is_empty() {
                    return;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.history_query)
                            .hint_text("Search")
                            .desired_width(180.0)
                            .margin(egui::Margin::symmetric(10, 6)),
                    );
                });
            });
            if history.is_empty() {
                ui.add_space(6.0);
                ui.label(muted(
                    "Everything you dictate will appear here, newest first.",
                ));
                return;
            }
            ui.add_space(6.0);
            let query = self.history_query.trim().to_lowercase();
            let matches: Vec<&crate::history::HistoryEntry> = history
                .iter()
                .rev()
                .filter(|entry| query.is_empty() || entry.text.to_lowercase().contains(&query))
                .collect();
            if matches.is_empty() {
                ui.label(muted("No transcripts match your search."));
                return;
            }
            let now = crate::history::now_ms();
            let mut day = None;
            for entry in matches.iter().take(self.history_limit) {
                let key = crate::history::day_key(entry.at);
                if day != Some(key) {
                    day = Some(key);
                    ui.add_space(6.0);
                    ui.label(
                        muted(crate::history::day_label(entry.at, now))
                            .size(12.5)
                            .strong(),
                    );
                    ui.add_space(2.0);
                }
                self.history_entry(ui, entry);
                ui.add_space(4.0);
            }
            if matches.len() > self.history_limit {
                ui.add_space(4.0);
                let older = matches.len() - self.history_limit;
                if quiet_button(ui, &format!("Show older ({older})")).clicked() {
                    self.history_limit += crate::overlay::HISTORY_PAGE;
                }
            }
        });
    }

    fn history_entry(&mut self, ui: &mut egui::Ui, entry: &crate::history::HistoryEntry) {
        egui::Frame::new()
            .fill(theme::WINDOW.lerp_to_gamma(theme::CARD, 0.5))
            .stroke(egui::Stroke::new(1.0, theme::CARD_STROKE))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(muted(crate::history::time_label(entry.at)).size(12.5));
                    if let Some(app) = &entry.app {
                        chip(ui, app, theme::MUTED);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let copied = self.history_copied.is_some_and(|(at, since)| {
                            at == entry.at && since.elapsed() < Duration::from_millis(1500)
                        });
                        let button = if copied {
                            egui::Button::new(
                                egui::RichText::new("Copied")
                                    .size(13.0)
                                    .color(theme::ACCENT_TEXT),
                            )
                        } else {
                            egui::Button::new(egui::RichText::new("Copy").size(13.0))
                        };
                        if ui.add(button.min_size(egui::vec2(64.0, 26.0))).clicked() {
                            match mumbl_platform::copy_text(&entry.text) {
                                Ok(()) => {
                                    self.history_copied = Some((entry.at, Instant::now()));
                                    ui.ctx().request_repaint_after(Duration::from_millis(1500));
                                }
                                Err(error) => self.shared.set_error(format!("{error:#}")),
                            }
                        }
                    });
                });
                ui.add(
                    egui::Label::new(egui::RichText::new(&entry.text).size(14.5))
                        .wrap()
                        .selectable(true),
                );
                if !entry.raw.is_empty() && entry.raw != entry.text {
                    egui::CollapsingHeader::new(muted("Raw transcript").size(12.5))
                        .id_salt(("history-raw", entry.at))
                        .show_unindented(ui, |ui| {
                            ui.add(
                                egui::Label::new(muted(&entry.raw).size(13.0))
                                    .wrap()
                                    .selectable(true),
                            );
                        });
                }
            });
    }
}
