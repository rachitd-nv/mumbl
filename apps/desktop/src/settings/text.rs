use super::*;

impl MumblApp {
    pub(crate) fn settings_text(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_title(ui, "Delivery");
            let mut config = lock(&self.shared.config).clone();
            let changed = setting_row(
                ui,
                "Paste automatically",
                "Attempts to paste into the field that was focused when you started. Check the result; apps do not confirm receipt. Never presses Enter. When off, the transcript is copied to the clipboard instead.",
                |ui| toggle(ui, &mut config.automatic_delivery),
            );
            let history_changed = setting_row(
                ui,
                "Keep transcripts",
                "Optional. Saves transcripts on this computer so the Overview list survives restarts. Turning this off deletes the saved transcripts.",
                |ui| toggle(ui, &mut config.keep_history),
            );
            let entries = lock(&self.shared.history).len();
            setting_row(
                ui,
                "Clear transcripts",
                &match entries {
                    0 => "There are no saved transcripts.".to_owned(),
                    1 => "Deletes the 1 saved transcript. This cannot be undone.".to_owned(),
                    n => format!("Deletes all {n} saved transcripts. This cannot be undone."),
                },
                |ui| {
                    // A second click within a few seconds confirms.
                    let armed = self
                        .history_clear_armed
                        .filter(|at| at.elapsed() < Duration::from_secs(4));
                    let button = if armed.is_some() {
                        egui::Button::new(egui::RichText::new("Confirm clear").color(theme::DANGER))
                            .stroke(egui::Stroke::new(1.0, theme::DANGER.gamma_multiply(0.5)))
                    } else {
                        egui::Button::new("Clear")
                    };
                    if ui
                        .add_enabled(
                            entries > 0,
                            button
                                .min_size(egui::vec2(0.0, 34.0))
                                .corner_radius(egui::CornerRadius::same(8)),
                        )
                        .clicked()
                    {
                        if armed.is_some() {
                            self.shared.clear_history();
                            self.history_clear_armed = None;
                        } else {
                            self.history_clear_armed = Some(Instant::now());
                            ui.ctx().request_repaint_after(Duration::from_secs(4));
                        }
                    }
                },
            );
            if changed || history_changed {
                *lock(&self.shared.config) = config.clone();
                if history_changed && !config.keep_history {
                    self.shared.clear_history();
                }
                self.save_config_or_report(&config);
            }
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Text cleanup");
            let mut config = lock(&self.shared.config).clone();
            let options = &mut config.text_cleanup;
            let mut changed = setting_row(
                ui,
                "Smart punctuation",
                "Sentence formatting and punctuation spacing. Preserves line breaks.",
                |ui| toggle(ui, &mut options.smart_punctuation),
            );
            changed |= setting_row(
                ui,
                "English cleanup",
                "Enables English-specific rules without changing the recognition language.",
                |ui| toggle(ui, &mut options.english),
            );
            ui.add_enabled_ui(options.english, |ui| {
                changed |= setting_row(ui, "Remove fillers", "Removes um, uh and clearly delimited filler phrases. Keeps ordinary uses such as I like it.", |ui| toggle(ui, &mut options.remove_fillers));
                changed |= setting_row(ui, "Spoken commands", "Say new line, new paragraph, comma, period, question mark, colon, all caps and a word, or scratch that to drop the last sentence. Say literal before a command to keep the words.", |ui| toggle(ui, &mut options.spoken_commands));
                changed |= setting_row(ui, "Self-corrections", "Keeps only the corrected number or day in phrases like two, actually three or Tuesday, I mean Wednesday.", |ui| toggle(ui, &mut options.self_corrections));
                changed |= setting_row(ui, "Numbers and dates", "Formats explicit English times, calendar dates, web and email addresses and small quantities. Leaves ambiguous expressions unchanged.", |ui| toggle(ui, &mut options.normalize_numbers_dates));
                ui.add_enabled_ui(options.normalize_numbers_dates, |ui| {
                    changed |= setting_row(ui, "Always use digits", "Writes every spoken number as digits, e.g. one becomes 1. Keeps pronoun uses such as no one.", |ui| toggle(ui, &mut options.numbers_as_digits));
                });
                changed |= setting_row(ui, "Experimental clean speech bias", "Adds a clean-style example to recognition context. May affect recognized words; off by default.", |ui| toggle(ui, &mut options.experimental_prompt_bias));
            });
            if changed {
                *lock(&self.shared.config) = config.clone();
                self.save_config_or_report(&config);
            }
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Vocabulary");
            ui.add(
                egui::Label::new(muted(
                    "Names, jargon and acronyms you use, one per line or separated by commas. Recognition favours these spellings.",
                ))
                .wrap(),
            );
            ui.add_space(8.0);
            let draft = self
                .vocabulary_draft
                .get_or_insert_with(|| lock(&self.shared.config).vocabulary.join("\n"));
            let response = ui.add(
                egui::TextEdit::multiline(draft)
                    .hint_text("Kubernetes\nNeMo\nMumbl")
                    .desired_rows(4)
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(10, 8)),
            );
            if response.lost_focus() {
                let terms: Vec<String> = draft
                    .split(['\n', ','])
                    .map(|term| term.trim().to_owned())
                    .filter(|term| !term.is_empty())
                    .collect();
                let mut config = lock(&self.shared.config);
                if config.vocabulary != terms {
                    config.vocabulary = terms;
                    let snapshot = config.clone();
                    drop(config);
                    self.save_config_or_report(&snapshot);
                }
            }
            ui.add_space(8.0);
            let mut config = lock(&self.shared.config).clone();
            if setting_row(
                ui,
                "Use screen context",
                "Adds the window title and any highlighted text to recognition context so on-screen names are spelled right. Read locally when you start dictating; off by default.",
                |ui| toggle(ui, &mut config.screen_context),
            ) {
                *lock(&self.shared.config) = config.clone();
                self.save_config_or_report(&config);
            }
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "App styles");
            ui.add(
                egui::Label::new(muted(
                    "Chat leaves off the final period. Raw skips automatic capitals and periods, for terminals and code. Other apps use prose. Applies where the focused app is known (X11).",
                ))
                .wrap(),
            );
            ui.add_space(8.0);
            let last_app = lock(&self.shared.last_app).clone();
            // Laid out from the right so the field takes exactly what is left.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let add = primary_button(ui, "Add", !self.profile_app.trim().is_empty());
                egui::ComboBox::from_id_salt("profile_style")
                    .width(120.0)
                    .selected_text(self.profile_style.label())
                    .show_ui(ui, |ui| {
                        for style in mumbl_core::AppStyle::ALL {
                            ui.selectable_value(&mut self.profile_style, style, style.label());
                        }
                    });
                let width = ui.available_width();
                text_field(
                    ui,
                    &mut self.profile_app,
                    last_app.as_deref().unwrap_or("App name, e.g. Slack"),
                    width,
                );
                if add.clicked() {
                    let app = self.profile_app.trim().to_owned();
                    let mut config = lock(&self.shared.config);
                    config
                        .app_profiles
                        .retain(|p| !p.app.eq_ignore_ascii_case(&app));
                    config.app_profiles.push(mumbl_core::AppProfile {
                        app,
                        style: self.profile_style,
                    });
                    let snapshot = config.clone();
                    drop(config);
                    self.save_config_or_report(&snapshot);
                    self.profile_app.clear();
                }
            });
            if let Some(app) = last_app.filter(|_| self.profile_app.is_empty()) {
                ui.add_space(4.0);
                if subtle_button(ui, &format!("Use last dictated app: {app}")).clicked() {
                    self.profile_app = app;
                }
            }
            let profiles = lock(&self.shared.config).app_profiles.clone();
            let mut remove_index = None;
            for (index, profile) in profiles.iter().enumerate() {
                hairline(ui);
                ui.horizontal(|ui| {
                    ui.label(&profile.app);
                    chip(ui, profile.style.label(), theme::MUTED);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if subtle_button(ui, "Remove").clicked() {
                            remove_index = Some(index);
                        }
                    });
                });
            }
            if let Some(index) = remove_index {
                let mut config = lock(&self.shared.config);
                config.app_profiles.remove(index);
                let snapshot = config.clone();
                drop(config);
                self.save_config_or_report(&snapshot);
            }
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Phrase replacements");
            ui.add(
                egui::Label::new(muted(
                    "Replacements applied in order after recognition. Whole-word rules ignore case and leave longer words alone. The raw transcript is kept alongside.",
                ))
                .wrap(),
            );
            ui.add_space(8.0);
            // Right to left: the fields split whatever the button leaves.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let add = primary_button(ui, "Add", !self.replacement_from.trim().is_empty());
                let to_width = 16.0;
                let width =
                    (ui.available_width() - to_width - 2.0 * ui.spacing().item_spacing.x) / 2.0;
                text_field(ui, &mut self.replacement_to, "Replace with", width);
                ui.add_sized([to_width, 20.0], egui::Label::new(muted("to")));
                text_field(ui, &mut self.replacement_from, "Heard phrase", width);
                if add.clicked() {
                    let mut config = lock(&self.shared.config);
                    config.replacements.push(mumbl_core::Replacement {
                        from: self.replacement_from.clone(),
                        to: self.replacement_to.clone(),
                        whole_word: self.replacement_whole_word,
                    });
                    let snapshot = config.clone();
                    drop(config);
                    self.save_config_or_report(&snapshot);
                    self.replacement_from.clear();
                    self.replacement_to.clear();
                }
            });
            ui.checkbox(&mut self.replacement_whole_word, "Whole words only");
            let replacements = lock(&self.shared.config).replacements.clone();
            if replacements.is_empty() {
                ui.add_space(6.0);
                ui.label(muted("No replacements yet.").size(13.0));
            }
            let mut remove_index = None;
            for (index, replacement) in replacements.iter().enumerate() {
                hairline(ui);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&replacement.from).monospace());
                    ui.label(muted("to"));
                    ui.label(egui::RichText::new(&replacement.to).monospace());
                    if !replacement.whole_word {
                        chip(ui, "Anywhere", theme::MUTED);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if subtle_button(ui, "Remove").clicked() {
                            remove_index = Some(index);
                        }
                    });
                });
            }
            if let Some(index) = remove_index {
                let mut config = lock(&self.shared.config);
                config.replacements.remove(index);
                let snapshot = config.clone();
                drop(config);
                self.save_config_or_report(&snapshot);
            }
        });
    }
}
