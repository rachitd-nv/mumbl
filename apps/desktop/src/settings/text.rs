use super::*;

impl MumblApp {
    pub(crate) fn settings_text(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_title(ui, "Delivery");
            let mut config = lock(&self.shared.config).clone();
            let changed = setting_row(
                ui,
                "Paste automatically",
                "Pastes into the field that was focused when you started. Never presses Enter. When off, the transcript is copied to the clipboard instead.",
                |ui| toggle(ui, &mut config.automatic_delivery),
            );
            if changed {
                *lock(&self.shared.config) = config.clone();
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
                changed |= setting_row(ui, "Spoken commands", "Say new line, new paragraph, comma or period. Say literal period to keep the word.", |ui| toggle(ui, &mut options.spoken_commands));
                changed |= setting_row(ui, "Numbers and dates", "Formats explicit English times, calendar dates and small quantities. Leaves ambiguous expressions unchanged.", |ui| toggle(ui, &mut options.normalize_numbers_dates));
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
            card_title(ui, "Phrase replacements");
            ui.add(
                egui::Label::new(muted(
                    "Literal replacements applied in order after recognition. The raw transcript is kept alongside.",
                ))
                .wrap(),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let width = ((ui.available_width() - 140.0) / 2.0).max(120.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.replacement_from)
                        .hint_text("Heard phrase")
                        .desired_width(width)
                        .margin(egui::Margin::symmetric(10, 8)),
                );
                ui.label(muted("to"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.replacement_to)
                        .hint_text("Replace with")
                        .desired_width(width)
                        .margin(egui::Margin::symmetric(10, 8)),
                );
                if primary_button(ui, "Add", !self.replacement_from.trim().is_empty()).clicked() {
                    let mut config = lock(&self.shared.config);
                    config.replacements.push(mumbl_core::Replacement {
                        from: self.replacement_from.clone(),
                        to: self.replacement_to.clone(),
                    });
                    let snapshot = config.clone();
                    drop(config);
                    self.save_config_or_report(&snapshot);
                    self.replacement_from.clear();
                    self.replacement_to.clear();
                }
            });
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
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Remove").clicked() {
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
