use super::*;
use egui::{Align, Layout, Rect, RichText, Sense, Stroke, Ui, UiBuilder, vec2};
use mumbl_asr::{
    MODEL_PROFILES, ModelProfile, PARAKEET_MODEL, WHISPER_TURBO_Q5, english_only, is_parakeet,
};

// Keep three columns at every window size. For a specific non-English
// language, lead with Whisper Turbo Q5 and include multilingual Turbo.
fn for_english(config: &UserConfig) -> bool {
    english_only(&config.model) || config.language.as_deref().is_none_or(|code| code == "en")
}

fn featured(profile: &ModelProfile, english: bool) -> bool {
    match profile.name {
        PARAKEET_MODEL => english,
        "large-v3-turbo" => !english,
        // Keep the three Whisper columns for any language; these cover 25.
        name if is_parakeet(name) => false,
        _ => profile.multilingual,
    }
}

pub(super) fn selection_is_featured(config: &UserConfig) -> bool {
    MODEL_PROFILES
        .iter()
        .any(|p| p.name == config.model && featured(p, for_english(config)))
}

/// The language a model always uses, shown in place of the picker.
fn fixed_language(model: &str) -> Option<&'static str> {
    if english_only(model) {
        Some("English")
    } else if is_parakeet(model) {
        // Multilingual Parakeet detects the language and ignores a hint.
        Some("Detected automatically")
    } else {
        None
    }
}

fn languages(profile: &ModelProfile) -> &'static str {
    if is_parakeet(profile.name) && profile.multilingual {
        "25 European languages"
    } else if profile.multilingual {
        "Multilingual"
    } else {
        "English only"
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Install,
    Use,
    Remove,
}

fn model_button(ui: &mut Ui, label: &str, description: String) -> bool {
    let response = quiet_button(ui, label);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &description)
    });
    response.on_hover_text(description).clicked()
}

impl MumblApp {
    pub(super) fn settings_model(&mut self, parent: &Ui, phase: SessionPhase) {
        let ctx = parent.ctx();
        let screen = ctx.content_rect();
        let pad = if screen.width() < 720. { 14 } else { 22 };
        let width = (screen.width() - 32.).min(806.) - 2. * (pad as f32 + 1.);
        let busy = phase_busy(phase);
        let (model, english) = {
            let config = lock(&self.shared.config);
            (config.model.clone(), for_english(&config))
        };
        let more = self.settings_cache.more_models;
        let dialog = egui::Modal::new(egui::Id::new("speech-models"))
            .backdrop_color(egui::Color32::from_black_alpha(155))
            .frame(
                egui::Frame::new()
                    .fill(theme::SIDEBAR)
                    .stroke(Stroke::new(1., theme::FIELD_HOVER))
                    .corner_radius(12)
                    .inner_margin(egui::Margin::symmetric(pad, 12)),
            )
            .show(ctx, |ui| {
                ui.set_style(parent.style().clone());
                ui.set_width(width);
                ui.set_max_height(screen.height() - 60.);
                if ui.is_sizing_pass() {
                    ctx.request_discard("Measure the speech model dialog before painting");
                }
                let reveal_error = self.model_header(ui, phase, &model, more);
                ui.add_space(16.);
                ui.spacing_mut().scroll.floating_allocated_width = 10.;
                ui.spacing_mut().scroll.bar_width = 6.;
                egui::ScrollArea::vertical()
                    .id_salt(("model-list", more))
                    .max_height(screen.height() - 110.)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        self.alert_ui(ui, reveal_error);
                        if busy {
                            ui.label(
                                muted("Finish dictating to change or remove models.").size(12.),
                            );
                            ui.add_space(12.);
                        }
                        if more {
                            self.more_models(ui, &model, busy, english);
                        } else {
                            self.compare_models(ui, &model, busy, english);
                            self.more_models_link(ui, &model, english);
                        }
                        shell::follow_keyboard_focus(ui);
                    });
            });
        let escape_for_recording = (phase == SessionPhase::Recording && {
            let config = lock(&self.shared.config);
            config.cancel_hotkey == mumbl_core::Hotkey::ESCAPE
                && crate::input::cancel_allowed(&config)
        }) || lock(&self.shared.escape_cancelled_at)
            .is_some_and(|at| at.elapsed() < Duration::from_millis(250));
        if dialog.response.should_close()
            || (!dialog.any_popup_open && dialog.backdrop_response.clicked())
        {
            self.go_to(Destination::Model);
        } else if !escape_for_recording && dialog.should_close() && !dialog.any_popup_open {
            if more {
                self.settings_cache.more_models = false;
            } else {
                self.go_to(Destination::Model);
            }
        }
        if more != self.settings_cache.more_models && self.settings_page == SettingsPage::AllModels
        {
            if more {
                self.settings_cache.focus = Some(Destination::MoreModels);
            }
            ctx.request_repaint();
        }
    }

    fn model_header(&mut self, ui: &mut Ui, phase: SessionPhase, model: &str, more: bool) -> bool {
        let heading = |text| {
            RichText::new(text)
                .size(15.)
                .family(crate::fonts::semibold())
        };
        ui.horizontal(|ui| {
            if more {
                if icon_button(ui, Icon::Back, "Back to comparison").clicked() {
                    self.settings_cache.more_models = false;
                }
                ui.label(heading("More models"));
            } else {
                ui.label(heading("Speech model for"));
                egui::Frame::new()
                    .fill(theme::FIELD)
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(4, 0))
                    .show(ui, |ui| {
                        self.language_picker(ui, fixed_language(model), "Any language")
                    });
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, Icon::Close, "Close model chooser").clicked() {
                    ui.close();
                }
                if phase_busy(phase)
                    || lock(&self.shared.error).is_some()
                    || self.settings_cache.target.is_some()
                {
                    self.status_ui(ui, phase)
                } else {
                    false
                }
            })
            .inner
        })
        .inner
    }

    fn compare_models(&mut self, ui: &mut Ui, model: &str, busy: bool, english: bool) {
        let profiles = MODEL_PROFILES.iter().filter(|p| featured(p, english));
        let recommended = profiles
            .clone()
            .find(|p| p.recommended)
            .map_or(WHISPER_TURBO_Q5, |p| p.name);
        let area = ui.available_rect_before_wrap();
        let stub = (area.width() * 0.20).clamp(108., 156.);
        let column = (area.width() - stub) / profiles.clone().count() as f32;
        let inset = if column < 170. { 8. } else { 14. };
        let x = |i: usize| area.left() + stub + i as f32 * column;
        let background = ui.painter().add(egui::Shape::Noop);
        let mut top = area.top();
        for (i, profile) in profiles.clone().enumerate() {
            let header = Rect::from_min_max(
                egui::pos2(x(i) + inset, area.top() + 13.),
                egui::pos2(x(i + 1) - inset, area.bottom()),
            );
            let mut cell = ui.new_child(UiBuilder::new().max_rect(header));
            if profile.name == recommended {
                cell.label(
                    RichText::new("Recommended")
                        .color(theme::ACCENT_TEXT)
                        .size(12.),
                );
            }
            cell.add_space((header.top() + 19. - cell.cursor().top()).max(0.));
            cell.label(
                RichText::new(profile.label)
                    .size(14.)
                    .family(crate::fonts::semibold()),
            )
            .on_hover_text(profile.name);
            cell.add_space(5.);
            cell.add(egui::Label::new(muted(profile.description).size(12.)).wrap());
            top = top.max(cell.min_rect().bottom() + 16.);
        }

        let height = 40.;
        let rows = ["Best for", "Languages", "Model size", "Hardware"];
        for (index, label) in rows.iter().enumerate() {
            let y = top + index as f32 * height;
            ui.painter()
                .hline(area.x_range(), y, Stroke::new(1., theme::CARD_STROKE));
            let rect = Rect::from_min_size(egui::pos2(area.left(), y), vec2(stub, height));
            let mut row = ui.new_child(
                UiBuilder::new()
                    .max_rect(rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            row.label(muted(*label).size(13.));
        }
        let action_y = top + rows.len() as f32 * height;
        ui.painter().hline(
            area.x_range(),
            action_y,
            Stroke::new(1., theme::CARD_STROKE),
        );
        let bottom = action_y + 52.;
        for (i, profile) in profiles.enumerate() {
            let (priority, hardware) = match profile.name {
                WHISPER_TURBO_Q5 => ("Everyday use", "CPU or GPU"),
                PARAKEET_MODEL => ("Speed", "CPU or GPU"),
                "large-v3-turbo" => ("Speed", "GPU preferred"),
                _ => ("Accuracy", "GPU preferred"),
            };
            let state = self
                .settings_cache
                .models()
                .availability(profile.name, model);
            if state == Availability::Selected {
                let rect =
                    Rect::from_min_max(egui::pos2(x(i), area.top()), egui::pos2(x(i + 1), bottom));
                ui.painter()
                    .set(background, egui::Shape::rect_filled(rect, 8, theme::FIELD));
            }
            let values = [
                priority,
                languages(profile),
                profile.approximate_size,
                hardware,
            ];
            for (r, value) in values.iter().enumerate() {
                let rect = Rect::from_min_size(
                    egui::pos2(x(i) + inset, top + r as f32 * height),
                    vec2(column - 2. * inset, height),
                );
                let mut row = ui.new_child(
                    UiBuilder::new()
                        .max_rect(rect)
                        .layout(Layout::left_to_right(Align::Center)),
                );
                row.label(RichText::new(*value).size(13.).color(if r == 0 {
                    theme::TEXT
                } else {
                    theme::MUTED
                }));
            }
            let rect = Rect::from_min_size(
                egui::pos2(x(i) + inset, action_y),
                vec2(column - 2. * inset, 52.),
            );
            let mut actions = ui.new_child(
                UiBuilder::new()
                    .id_salt(profile.name)
                    .max_rect(rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            self.model_actions(&mut actions, profile, state, busy);
        }
        ui.advance_cursor_after_rect(Rect::from_min_max(
            area.min,
            egui::pos2(area.right(), bottom),
        ));
    }

    fn more_models_link(&mut self, ui: &mut Ui, model: &str, english: bool) {
        let mut extra = MODEL_PROFILES.iter().filter(|p| !featured(p, english));
        let label = format!("{} more models", extra.clone().count());
        let hint = match extra.find(|p| p.name == model) {
            Some(p) if self.shared.model_load_failed.load(Ordering::SeqCst) => {
                RichText::new(format!("Repair {}", p.label)).color(theme::WARN)
            }
            Some(p)
                if self.settings_cache.models().availability(model, model)
                    == Availability::Selected =>
            {
                RichText::new(format!("{} in use", p.label)).color(theme::ACCENT_TEXT)
            }
            _ => muted(""),
        };
        ui.add_space(6.);
        let (rect, link) = ui.allocate_exact_size(vec2(ui.available_width(), 38.), Sense::click());
        link.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label));
        if link.hovered() {
            ui.painter().rect_filled(rect, 6, theme::CARD);
        }
        let mut row = ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        row.add(egui::Label::new(muted(label).size(13.)).selectable(false));
        row.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let (icon, _) = ui.allocate_exact_size(vec2(18., 18.), Sense::hover());
            icons::draw(ui.painter(), icon.center(), Icon::Chevron, theme::MUTED);
            ui.add(egui::Label::new(hint.size(12.)).selectable(false));
        });
        self.focus_destination(Destination::MoreModels, &link);
        focus_ring(ui, &link, 6);
        if link
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            self.settings_cache.more_models = true;
        }
    }

    fn more_models(&mut self, ui: &mut Ui, model: &str, busy: bool, english: bool) {
        let extra = MODEL_PROFILES.iter().filter(|p| !featured(p, english));
        for profile in extra {
            let state = self
                .settings_cache
                .models()
                .availability(profile.name, model);
            let y = ui.cursor().top();
            ui.painter().hline(
                ui.max_rect().x_range(),
                y,
                Stroke::new(1., theme::CARD_STROKE),
            );
            let languages = languages(profile);
            let detail = if matches!(state, Availability::Installed | Availability::Selected) {
                format!(
                    "{languages} · {} · {}",
                    profile.approximate_size, profile.description
                )
            } else {
                format!("{languages} · {}", profile.description)
            };
            control_row(ui, profile.label, &detail, 144., |ui| {
                self.model_actions(ui, profile, state, busy);
            });
        }
        ui.add_space(6.);
        let used: u64 = self
            .settings_cache
            .models()
            .sizes
            .iter()
            .filter(|(name, _)| name.as_str() != model)
            .filter_map(|(_, size)| *size)
            .sum();
        if used > 0 {
            ui.add_space(8.);
            let size = if used >= 1_000_000_000 {
                format!("{:.1} GB", used as f64 / 1_000_000_000.)
            } else {
                format!("{} MB", used / 1_000_000)
            };
            ui.label(muted(format!("Other installed models use {size}.")).size(12.));
        }
    }

    fn model_actions(
        &mut self,
        ui: &mut Ui,
        profile: &ModelProfile,
        state: Availability,
        busy: bool,
    ) {
        let target = self.settings_cache.target;
        let name = profile.name;
        ui.spacing_mut().item_spacing.x = 5.;
        ui.spacing_mut().button_padding.x = 8.;
        if target == Some(name) {
            ui.spinner();
            ui.label(muted("Working…").size(12.));
            return;
        }
        ui.add_enabled_ui(target.is_none() && !busy, |ui| {
            let failed = state == Availability::Selected
                && self.shared.model_load_failed.load(Ordering::SeqCst);
            match state {
                Availability::Checking => {
                    ui.label(muted("Checking…").size(12.));
                }
                Availability::Missing => {
                    let label = format!("Download {}", profile.approximate_size);
                    if model_button(ui, &label, format!("Download and use {}", profile.label)) {
                        self.request_model(name, Action::Install);
                    }
                }
                Availability::Selected if failed => {
                    if model_button(
                        ui,
                        "Verify / repair",
                        format!("Verify or repair {}", profile.label),
                    ) {
                        self.request_model(name, Action::Install);
                    }
                }
                Availability::Selected | Availability::Installed => {
                    let active = state == Availability::Selected;
                    if active {
                        let (dot, _) = ui.allocate_exact_size(vec2(8., 8.), Sense::hover());
                        ui.painter()
                            .circle_filled(dot.center(), 4., theme::ACCENT_TEXT);
                        ui.label(
                            RichText::new("In use")
                                .size(13.)
                                .family(crate::fonts::semibold()),
                        );
                    } else if model_button(ui, "Use", format!("Use {}", profile.label)) {
                        self.request_model(name, Action::Use);
                    }
                    let menu = icon_button(ui, Icon::More, &format!("Manage {}", profile.label));
                    let mut action = None;
                    let repair = if active {
                        "Verify / repair"
                    } else {
                        "Repair and use"
                    };
                    dictation::picker(
                        &menu,
                        176.,
                        &mut action,
                        std::iter::once((Some(Action::Install), repair))
                            .chain((!active).then_some((Some(Action::Remove), "Remove model"))),
                    );
                    if let Some(action) = action {
                        self.request_model(name, action);
                    }
                }
            }
        });
    }

    pub(super) fn request_model(&mut self, name: &'static str, action: Action) {
        let shared = self.shared.clone();
        if phase_busy(lock(&shared.machine).phase())
            || shared.model_installing.swap(true, Ordering::SeqCst)
        {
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
        let fixed = fixed_language(&lock(&self.shared.config).model);
        let description = match fixed {
            Some("English") => "For other languages, choose Whisper Turbo Q5.",
            Some(_) => "Parakeet detects one of 25 European languages.",
            None => "",
        };
        row(
            ui,
            Some(Icon::Language),
            "Language",
            description,
            136.,
            |ui| {
                self.language_picker(ui, fixed, "Automatic");
            },
        );
    }

    fn language_picker(&self, ui: &mut Ui, fixed: Option<&str>, automatic: &str) {
        let mut language = lock(&self.shared.config).language.clone();
        let before = language.clone();
        ui.add_enabled_ui(fixed.is_none(), |ui| {
            let selected = language
                .as_deref()
                .and_then(|code| mumbl_asr::LANGUAGES.iter().find(|(c, _)| *c == code))
                .map_or(automatic, |(_, name)| *name);
            let response = value_button(ui, "Language", fixed.unwrap_or(selected), Icon::Down);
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
        if language != before {
            self.edit_config(|c| c.language = language);
        }
    }
}
