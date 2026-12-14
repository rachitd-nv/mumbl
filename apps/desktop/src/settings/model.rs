use super::*;

pub(super) enum Action {
    Install,
    Use,
    Remove,
}

impl MumblApp {
    pub(super) fn settings_model(&mut self, ui: &mut egui::Ui) {
        let model = lock(&self.shared.config).model.clone();
        let target = self.settings_cache.target;
        let mut request = None;
        let busy = phase_busy(lock(&self.shared.machine).phase());
        if busy {
            ui.label(muted("Finish dictating to change or remove models.").size(12.));
            ui.add_space(12.);
        }
        group(ui, |ui| {
            for (i, profile) in mumbl_asr::MODEL_PROFILES.iter().enumerate() {
                let state = self
                    .settings_cache
                    .models()
                    .availability(profile.name, &model);
                if i > 0 {
                    rule(ui);
                }
                let language = if profile.multilingual {
                    "Any language"
                } else {
                    "English only"
                };
                let hint = if profile.recommended {
                    "Recommended · "
                } else {
                    ""
                };
                let label = if state == Availability::Selected {
                    format!("{}  ·  Selected", profile.label)
                } else {
                    profile.label.to_owned()
                };
                let description = format!(
                    "{hint}{} · {language} · {}\n{}",
                    profile.approximate_size, profile.name, profile.description
                );
                let width = match state {
                    Availability::Installed => 228.,
                    Availability::Selected => 122.,
                    _ => 102.,
                };
                ui.push_id(profile.name, |ui| {
                    control_row(ui, &label, &description, width, |ui| {
                        if target == Some(profile.name) {
                            ui.label(muted("Working…").size(12.));
                            ui.spinner();
                            return;
                        }
                        ui.add_enabled_ui(target.is_none() && !busy, |ui| match state {
                            Availability::Checking => {
                                ui.label(muted("Checking…"));
                            }
                            Availability::Selected | Availability::Missing => {
                                let label = if state == Availability::Selected {
                                    "Verify / repair"
                                } else {
                                    "Download"
                                };
                                if quiet_button(ui, label).clicked() {
                                    request = Some((profile.name, Action::Install));
                                }
                            }
                            Availability::Installed => {
                                if quiet_button(ui, "Use").clicked() {
                                    request = Some((profile.name, Action::Use));
                                }
                                if subtle_button(ui, "Repair")
                                    .on_hover_text("Verify, repair and use this model")
                                    .clicked()
                                {
                                    request = Some((profile.name, Action::Install));
                                }
                                if subtle_button(ui, "Remove")
                                    .on_hover_text(format!(
                                        "Delete the {} model file",
                                        profile.approximate_size
                                    ))
                                    .clicked()
                                {
                                    request = Some((profile.name, Action::Remove));
                                }
                            }
                        });
                    });
                });
            }
        });
        if let Some((name, action)) = request {
            self.request_model(name, action);
        }
        ui.add_space(12.);
        let reclaimable: u64 = self
            .settings_cache
            .models()
            .sizes
            .iter()
            .filter(|(name, _)| name.as_str() != model)
            .filter_map(|(_, size)| *size)
            .sum();
        if reclaimable > 0 {
            ui.label(
                muted(format!(
                    "Other installed models use {} MB.",
                    reclaimable / 1_000_000
                ))
                .size(12.),
            );
        }
    }

    pub(super) fn request_model(&mut self, name: &'static str, action: Action) {
        let shared = self.shared.clone();
        if shared.model_installing.swap(true, Ordering::SeqCst) {
            return;
        }
        self.settings_cache.target = Some(name);
        thread::spawn(move || {
            let result = match action {
                Action::Use => mumbl_asr::verify_installed_model(name)
                    .and_then(|_| shared.activate_model(name)),
                Action::Install => {
                    mumbl_asr::install_model(name).and_then(|_| shared.activate_model(name))
                }
                Action::Remove if lock(&shared.config).model == name => Err(anyhow::anyhow!(
                    "Choose another model before removing this one."
                )),
                Action::Remove => mumbl_asr::remove_model(name),
            };
            if let Err(error) = result {
                shared.set_error(format!("Could not update {name}. {error:#}"));
            }
            shared.model_installing.store(false, Ordering::SeqCst);
            shared.repaint();
        });
    }

    pub(super) fn language_row(&self, ui: &mut egui::Ui) {
        let (model, mut language) = {
            let config = lock(&self.shared.config);
            (config.model.clone(), config.language.clone())
        };
        let english = model.ends_with(".en");
        let description = if english {
            "This model recognises English only."
        } else {
            ""
        };
        let before = language.clone();
        row(
            ui,
            Some(Icon::Language),
            "Language",
            description,
            136.,
            |ui| {
                ui.add_enabled_ui(!english, |ui| {
                    let selected = language
                        .as_deref()
                        .and_then(|code| mumbl_asr::LANGUAGES.iter().find(|(c, _)| *c == code))
                        .map_or("Automatic", |(_, name)| *name);
                    let response = value_button(
                        ui,
                        "Language",
                        if english { "English" } else { selected },
                        Icon::Down,
                    );
                    dictation::picker(
                        &response,
                        214.,
                        &mut language,
                        std::iter::once((None, "Detect automatically")).chain(
                            mumbl_asr::LANGUAGES
                                .into_iter()
                                .map(|(code, name)| (Some(code.to_owned()), name)),
                        ),
                    );
                });
            },
        );
        if language != before {
            self.edit_config(|c| c.language = language);
        }
    }
}
