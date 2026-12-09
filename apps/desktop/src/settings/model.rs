use super::*;

impl MumblApp {
    pub(crate) fn settings_model(&mut self, ui: &mut egui::Ui) {
        let model = lock(&self.shared.config).model.clone();
        let installing = self.shared.model_installing.load(Ordering::SeqCst);
        card(ui, |ui| {
            card_title(ui, "Models");
            ui.add(
                egui::Label::new(muted(
                    "Larger models recognise names, punctuation, and long phrases more reliably. Models download once and stay on this machine.",
                ))
                .wrap(),
            );
            ui.add_space(8.0);
            let mut remove: Option<&'static str> = None;
            for profile in mumbl_asr::MODEL_PROFILES.iter() {
                let installed = mumbl_asr::model_path(profile.name).is_file();
                let active = model == profile.name;
                // The active row carries the accent; everything else stays quiet.
                let frame = egui::Frame::new()
                    .fill(if active {
                        theme::ACCENT.gamma_multiply(0.08)
                    } else {
                        egui::Color32::TRANSPARENT
                    })
                    .stroke(if active {
                        egui::Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.35))
                    } else {
                        egui::Stroke::NONE
                    })
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(12, 10));
                let requested = frame
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let control_width = 210.0;
                            ui.vertical(|ui| {
                                ui.set_width(
                                    (ui.available_width() - control_width - 12.0).max(160.0),
                                );
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(profile.label)
                                            .size(15.0)
                                            .family(crate::fonts::semibold()),
                                    );
                                    if active {
                                        chip(ui, "Active", theme::ACCENT_TEXT);
                                    } else if profile.recommended {
                                        chip(ui, "Recommended", theme::INFO);
                                    }
                                    chip(
                                        ui,
                                        if profile.multilingual {
                                            "Any language"
                                        } else {
                                            "English only"
                                        },
                                        theme::MUTED,
                                    );
                                });
                                ui.add(
                                    egui::Label::new(
                                        muted(format!(
                                            "{} · {} · {}",
                                            profile.name,
                                            profile.approximate_size,
                                            profile.description
                                        ))
                                        .size(13.0),
                                    )
                                    .wrap(),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if active {
                                    chip(ui, "In use", theme::ACCENT_TEXT);
                                    ui.add_enabled(
                                        !installing,
                                        egui::Button::new("Verify / repair"),
                                    )
                                    .clicked()
                                } else if installed {
                                    let use_it = quiet_button(ui, "Use").clicked();
                                    let remove_it = ui
                                        .add(
                                            egui::Button::new(muted("Remove").size(13.5))
                                                .fill(egui::Color32::TRANSPARENT)
                                                .stroke(egui::Stroke::NONE)
                                                .min_size(egui::vec2(0.0, 34.0)),
                                        )
                                        .on_hover_text(format!(
                                            "Delete the {} file from this machine",
                                            profile.approximate_size
                                        ))
                                        .clicked();
                                    if remove_it {
                                        remove = Some(profile.name);
                                    }
                                    use_it
                                } else {
                                    ui.add_enabled(
                                        !installing,
                                        egui::Button::new(if installing {
                                            "Waiting…"
                                        } else {
                                            "Download"
                                        })
                                        .min_size(egui::vec2(0.0, 34.0))
                                        .corner_radius(egui::CornerRadius::same(8)),
                                    )
                                    .clicked()
                                }
                            })
                            .inner
                        })
                        .inner
                    })
                    .inner;
                if requested {
                    self.request_model(profile);
                }
                ui.add_space(2.0);
            }
            if let Some(name) = remove {
                match mumbl_asr::remove_model(name) {
                    Ok(()) => self.shared.set_status(format!("Removed {name}.")),
                    Err(error) => self.shared.set_error(format!("remove model: {error:#}")),
                }
            }
            if installing {
                hairline(ui);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(muted("Checking or repairing the selected model…"));
                });
            }
            let reclaimable: u64 = mumbl_asr::MODEL_PROFILES
                .iter()
                .filter(|profile| profile.name != model)
                .filter_map(|profile| mumbl_asr::installed_model_size(profile.name))
                .sum();
            if reclaimable > 0 {
                ui.add_space(6.0);
                ui.label(
                    muted(format!(
                        "{} MB of installed models are not in use.",
                        reclaimable / 1_000_000
                    ))
                    .size(12.5),
                );
            }
        });
        ui.add_space(14.0);

        card(ui, |ui| {
            card_title(ui, "Language");
            let english_only = model.ends_with(".en");
            let mut language = lock(&self.shared.config).language.clone();
            let label = |code: &Option<String>| {
                code.as_deref()
                    .and_then(|code| mumbl_asr::LANGUAGES.iter().find(|(c, _)| *c == code))
                    .map_or("Detect automatically", |(_, name)| *name)
            };
            let changed = setting_row(
                ui,
                "Recognition language",
                if english_only {
                    "The active model only recognises English. Choose an Any language model to use another language."
                } else {
                    "Choosing your language avoids misdetection on short phrases."
                },
                |ui| {
                    ui.add_enabled_ui(!english_only, |ui| {
                        let before = language.clone();
                        egui::ComboBox::from_id_salt("language")
                            .width(ui.available_width().min(220.0))
                            .selected_text(if english_only {
                                "English"
                            } else {
                                label(&language)
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut language, None, "Detect automatically");
                                for (code, name) in mumbl_asr::LANGUAGES {
                                    ui.selectable_value(&mut language, Some(code.to_owned()), name);
                                }
                            });
                        language != before
                    })
                    .inner
                },
            );
            if changed {
                let mut config = lock(&self.shared.config);
                config.language = language;
                let snapshot = config.clone();
                drop(config);
                self.save_config_or_report(&snapshot);
            }
        });
    }
}
