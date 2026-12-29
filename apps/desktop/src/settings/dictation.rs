use super::*;
use crate::input::{HotkeyCapture, HotkeySlot};
use egui::{Response, Ui};

impl MumblApp {
    pub(super) fn settings_dictation(&mut self, ui: &mut Ui) {
        let hold = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
        let (hotkey, cancel, mode, streaming, live_text, first) = {
            let config = lock(&self.shared.config);
            (
                config.dictation_hotkey,
                config.cancel_hotkey.label(),
                config.shortcut_mode(),
                config.streaming,
                config.live_text,
                !config.has_dictated,
            )
        };
        section(ui, "Recording");
        group(ui, |ui| {
            if hold {
                let title = if mode == mumbl_core::ShortcutMode::DoubleTapOnly {
                    "Double-tap to dictate"
                } else {
                    "Hold to dictate"
                };
                self.hotkey_row(ui, HotkeySlot::Dictation, title, "");
            } else {
                let hint = "Keyboard access is unavailable.";
                let icon = Some(Icon::Keyboard);
                row(ui, icon, "Hold to dictate", hint, 120., |ui| {
                    ui.label("Hold the dash");
                });
            }
            rule(ui);
            let mut next = mode;
            row(
                ui,
                Some(Icon::Tap),
                "Shortcut mode",
                &if hold {
                    mode_hint(mode, &cancel)
                } else {
                    "Requires the keyboard shortcut.".into()
                },
                150.,
                |ui| {
                    ui.add_enabled_ui(hold, |ui| {
                        let response = value_button(ui, "Shortcut mode", mode.label(), Icon::Down);
                        picker(
                            &response,
                            180.,
                            &mut next,
                            mumbl_core::ShortcutMode::ALL.map(|m| (m, m.label())),
                        );
                    });
                },
            );
            if next != mode {
                self.edit_config(|c| c.set_shortcut_mode(next));
            }
            rule(ui);
            self.microphone_row(ui);
            rule(ui);
            let current = lock(&self.shared.config).indicator_position;
            let mut next = current;
            row(
                ui,
                Some(Icon::Indicator),
                "Indicator",
                "Where the dash sits on the screen.",
                110.,
                |ui| {
                    let response = value_button(ui, "Indicator", current.label(), Icon::Down);
                    picker(
                        &response,
                        150.,
                        &mut next,
                        mumbl_core::IndicatorPosition::ALL.map(|p| (p, p.label())),
                    );
                },
            );
            if next != current {
                self.edit_config(|c| c.indicator_position = next);
            }
        });
        ui.add_space(20.);
        section(ui, "Recognition");
        group(ui, |ui| {
            self.model_summary(ui);
            rule(ui);
            self.language_row(ui);
            rule(ui);
            // One row for both settings: words can only show while transcribing.
            let current = (streaming, streaming && live_text);
            let mut next = current;
            row(
                ui,
                Some(Icon::Clock),
                "Transcribe while recording",
                "Process finished phrases as you pause.",
                130.,
                |ui| {
                    let label = match current {
                        (false, _) => "Off",
                        (true, false) => "On",
                        (true, true) => "On, show words",
                    };
                    let response =
                        value_button(ui, "Transcribe while recording", label, Icon::Down);
                    self.focus_destination(Destination::Timing, &response);
                    picker(
                        &response,
                        170.,
                        &mut next,
                        [
                            ((false, false), "Off"),
                            ((true, false), "On"),
                            ((true, true), "On, show words"),
                        ],
                    );
                },
            );
            if next != current {
                self.edit_config(|c| (c.streaming, c.live_text) = next);
            }
        });
        ui.add_space(12.);
        let paste_unavailable = !self.shared.automatic_paste_allowed()
            || self
                .settings_cache
                .desktop()
                .report
                .as_ref()
                .is_some_and(|r| r.automatic_delivery.is_none());
        if paste_unavailable {
            ui.label(
                muted("Automatic paste is unavailable here. Copy your text from History.")
                    .size(13.),
            );
            ui.add_space(8.);
        }
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 6.;
            ui.spacing_mut().interact_size.y = 22.;
            egui::CollapsingHeader::new(muted("How to dictate").size(13.))
                .id_salt(("dictation-help", first))
                .default_open(first)
                .show(ui, |ui| {
                    ui.label("Focus a text field, hold the dash while speaking, then release it. Mumbl never presses Enter.");
                    let keys = hotkey.label();
                    if hold && mode == mumbl_core::ShortcutMode::DoubleTapOnly {
                        ui.label(format!("You can also double-tap {keys}, then press it again to finish."));
                    } else if hold {
                        ui.label(format!("You can also hold {keys}. Let go of any of its keys to finish."));
                    } else {
                        ui.label(format!("On Wayland, enable keyboard access for {keys}. For a GNOME toggle shortcut, run mumblctl bind-gnome."));
                    }
                    if hotkey.modifiers() & mumbl_core::hotkey::SUPER != 0 {
                        ui.label("Super is the Windows key.");
                    }
                    if !paste_unavailable {
                        ui.label("Mumbl pastes automatically. If the text is missing, copy it from History.");
                    }
                });
        });
        ui.add_space(20.);
        section(ui, "More shortcuts");
        group(ui, |ui| {
            ui.add_enabled_ui(hold, |ui| {
                self.hotkey_row(
                    ui,
                    HotkeySlot::Raw,
                    "Raw dictation",
                    "Types the words as heard, without cleanup, replacements or Transforms.",
                );
                rule(ui);
                self.hotkey_row(
                    ui,
                    HotkeySlot::Cancel,
                    "Cancel recording",
                    "Drops the take. For Hold mode, turn it on in Audio.",
                );
            });
        });
        self.hotkey_dialog(ui);
    }

    /// A shortcut as key caps, and a button that opens the recorder.
    fn hotkey_row(&mut self, ui: &mut Ui, slot: HotkeySlot, title: &str, hint: &str) {
        let (current, default) = {
            let config = lock(&self.shared.config);
            (slot.get(&config), slot.get(&UserConfig::default()))
        };
        let dead_mouse = current.is_some_and(mumbl_core::Hotkey::is_mouse)
            && self
                .settings_cache
                .desktop()
                .report
                .as_ref()
                .is_some_and(|r| r.session_type != "x11");
        let (hint, look) = if dead_mouse {
            let hint = "Mouse buttons work as shortcuts only in an X11 session.";
            (hint, KeyLook::Problem)
        } else {
            (hint, KeyLook::Rest)
        };
        let names: Vec<_> = current.iter().flat_map(|hotkey| hotkey.parts()).collect();
        let caps = KeyCaps::new(ui, &names, 12.5);
        let changed = current != default;
        let width = 76. + if changed { 60. } else { 0. } + caps.width().max(44.);
        let (mut change, mut reset) = (false, false);
        row(ui, Some(Icon::Keyboard), title, hint, width, |ui| {
            let text = if current.is_some() { "Change" } else { "Set" };
            let button = quiet_button(ui, text);
            button.widget_info(|| {
                let name = format!("{text} the shortcut: {title}");
                egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), name)
            });
            change = button.clicked();
            if current.is_some() {
                caps.show(ui, look);
            } else {
                ui.label(muted("Not set").size(13.));
            }
            if changed {
                let text = if default.is_some() { "Reset" } else { "Clear" };
                reset = subtle_button(ui, text).clicked();
            }
        });
        if change || (reset && !self.set_hotkey(slot, default)) {
            let mut capture = HotkeyCapture::new(slot);
            if let Some(default) = default.filter(|_| reset) {
                // The default is taken now; the dialog says by what.
                (capture.modifiers, capture.key) = (default.modifiers(), default.key());
                capture.done = true;
            }
            *lock(&self.shared.hotkey_capture) = Some(capture);
            ui.ctx().request_repaint();
        }
    }

    /// Shows the keys as they are pressed. Nothing changes until Save.
    fn hotkey_dialog(&mut self, parent: &Ui) {
        let (slot, modifiers, key, done, started, answer) = {
            let mut capture = lock(&self.shared.hotkey_capture);
            let Some(capture) = capture.as_mut() else {
                return;
            };
            capture.shown(parent.input(|i| i.focused));
            (
                capture.slot,
                capture.modifiers,
                capture.key,
                capture.done,
                capture.started(),
                capture.answer.take(),
            )
        };
        let ctx = parent.ctx();
        ctx.request_repaint_after(Duration::from_millis(250));
        let (current, allowed) = {
            let config = lock(&self.shared.config);
            let allowed = mumbl_core::Hotkey::new(modifiers, key).and_then(|hotkey| {
                let mut next = config.clone();
                slot.set(&mut next, Some(hotkey));
                crate::input::check_hotkeys(&next, &config)
                    .map(|()| hotkey)
                    .map_err(|clash| format!("{clash} Try other keys."))
            });
            (slot.get(&config), allowed)
        };
        let desktop = self.settings_cache.desktop();
        let mouse = desktop
            .report
            .as_ref()
            .is_some_and(|r| r.session_type == "x11");
        // Two modifiers may be the start of a longer shortcut, so they are
        // judged only once let go.
        let judged = started && (done || key.is_some());
        let problem = allowed.as_ref().err().filter(|_| judged);
        let (mark, message) = match (&allowed, problem) {
            _ if !parent.input(|i| i.focused) => (None, "Click this window to go on."),
            (_, Some(problem)) => (Some(false), problem.as_str()),
            _ if !started => (
                None,
                if mouse {
                    "Hold two of Ctrl, Alt, Shift and Super, or press a key like F9 or a side mouse button."
                } else {
                    "Hold two of Ctrl, Alt, Shift and Super, or press a key like F9."
                },
            ),
            (Err(_), _) => (None, "Add another key."),
            (Ok(_), _) if !done => (None, "Let go to finish."),
            (Ok(hotkey), _) if current == Some(*hotkey) => {
                (Some(true), "This is the shortcut you have now.")
            }
            _ => (Some(true), "Ready to save. Press other keys to change it."),
        };
        let look = match (problem, done) {
            (Some(_), _) => KeyLook::Problem,
            (None, true) => KeyLook::Rest,
            (None, false) => KeyLook::Pressed,
        };
        let ready = done && allowed.is_ok();
        let (mut save, mut close) = (answer == Some(true) && ready, answer == Some(false));
        let dialog = egui::Modal::new(egui::Id::new("shortcut-recorder"))
            .backdrop_color(egui::Color32::from_black_alpha(155))
            .frame(
                egui::Frame::new()
                    .fill(theme::SIDEBAR)
                    .stroke(egui::Stroke::new(1., theme::FIELD_HOVER))
                    .corner_radius(12)
                    .inner_margin(20),
            )
            .show(ctx, |ui| {
                ui.set_style(parent.style().clone());
                ui.set_width(400.);
                let title = match slot {
                    HotkeySlot::Dictation => "Dictation shortcut",
                    HotkeySlot::Raw => "Raw dictation shortcut",
                    HotkeySlot::Cancel => "Cancel shortcut",
                };
                ui.label(
                    egui::RichText::new(title)
                        .size(15.)
                        .family(crate::fonts::semibold()),
                );
                ui.add_space(14.);
                let size = egui::vec2(ui.available_width(), 88.);
                let (tray, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                let edge = match problem {
                    Some(_) => theme::WARN,
                    None if done => theme::CARD_STROKE,
                    None => theme::ACCENT_TEXT,
                };
                ui.painter().rect(
                    tray,
                    8.,
                    theme::WINDOW,
                    egui::Stroke::new(1., edge),
                    egui::StrokeKind::Inside,
                );
                if started {
                    let names: Vec<_> = mumbl_core::hotkey::names(modifiers, key).collect();
                    let mut caps = KeyCaps::new(ui, &names, 17.);
                    if caps.width() > tray.width() - 24. {
                        caps = KeyCaps::new(ui, &names, 12.5);
                    }
                    let area =
                        egui::Rect::from_center_size(tray.center(), egui::vec2(caps.width(), 34.));
                    let mut inside = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(area)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    caps.show(&mut inside, look);
                } else {
                    let layout = egui::Layout::centered_and_justified(egui::Direction::LeftToRight);
                    ui.new_child(egui::UiBuilder::new().max_rect(tray).layout(layout))
                        .label(muted("Press the new shortcut").size(15.));
                }
                ui.add_space(12.);
                // Room for two lines, so the buttons stay where they are.
                let size = egui::vec2(ui.available_width(), 38.);
                ui.allocate_ui_with_layout(
                    size,
                    egui::Layout::left_to_right(egui::Align::Min),
                    |ui| {
                        ui.set_min_size(size);
                        if let Some(ok) = mark {
                            status_mark(ui, ok);
                        }
                        let text = egui::RichText::new(message).size(13.);
                        let color = if mark.is_some() {
                            theme::TEXT
                        } else {
                            theme::MUTED
                        };
                        ui.add(egui::Label::new(text.color(color)).wrap());
                    },
                );
                ui.add_space(12.);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 34.),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        ui.add_enabled_ui(ready, |ui| {
                            save |= enter_button(ui, "Save").clicked();
                        });
                        close |= quiet_button(ui, "Cancel").clicked();
                    },
                );
            });
        close |= dialog.should_close();
        // Saved before the recorder goes; the listener reads them in that order.
        if (save && self.set_hotkey(slot, allowed.ok())) || close {
            self.stop_recording_hotkey();
        }
    }

    /// False when another shortcut is in the way.
    fn set_hotkey(&mut self, slot: HotkeySlot, hotkey: Option<mumbl_core::Hotkey>) -> bool {
        let mut free = true;
        self.edit_config(|c| {
            let mut next = c.clone();
            slot.set(&mut next, hotkey);
            free = crate::input::check_hotkeys(&next, c).is_ok();
            if free {
                *c = next;
            }
        });
        free
    }

    /// Leaving the page drops a recording, so its keys can't be saved later.
    pub(super) fn stop_recording_hotkey(&mut self) {
        *lock(&self.shared.hotkey_capture) = None;
    }

    pub(super) fn focus_destination(&mut self, destination: Destination, response: &Response) {
        if self.settings_cache.focus == Some(destination) {
            response.scroll_to_me(Some(egui::Align::Center));
            response.request_focus();
            self.settings_cache.focus = None;
        }
    }

    pub(super) fn microphone_row(&mut self, ui: &mut Ui) {
        let current = lock(&self.shared.config).microphone.clone();
        let mut next = current.clone();
        let recording = self.shared.recording_source();
        let desktop = self.settings_cache.desktop();
        let fallback = recording
            .as_deref()
            .filter(|_| current.is_none())
            .and_then(|name| desktop.device(Some(name)));
        let detail = match (
            desktop.report.is_some(),
            desktop.device(current.as_deref()),
            &current,
        ) {
            (false, _, _) => "Checking input devices…".into(),
            (_, Some(headset), None) if fallback.is_some() => format!(
                "{} instead of {headset}, which is Bluetooth.",
                fallback.unwrap_or_default()
            ),
            (_, Some(device), _) => device.to_owned(),
            (_, None, Some(name)) => format!("{name} is unavailable"),
            (_, None, None) if desktop.sources().is_empty() => {
                "No microphones detected. Refresh in Diagnostics.".into()
            }
            _ => "Follows your system input.".into(),
        };
        let value = if current.is_none() {
            "System default"
        } else {
            "Specific device"
        };
        let response = row(ui, Some(Icon::Mic), "Microphone", &detail, 136., |ui| {
            let response = value_button(ui, "Microphone", value, Icon::Down);
            let default = desktop.device(None).map_or_else(
                || "System default".to_owned(),
                |name| format!("System default · {name}"),
            );
            picker(
                &response,
                320.,
                &mut next,
                std::iter::once((None, default.as_str())).chain(
                    desktop
                        .sources()
                        .iter()
                        .map(|source| (Some(source.name.clone()), source.description.as_str())),
                ),
            );
            response
        });
        self.focus_destination(Destination::Microphone, &response);
        if next != current {
            self.edit_config(|c| c.microphone = next);
        }
    }

    pub(super) fn model_summary(&mut self, ui: &mut Ui) {
        let model = lock(&self.shared.config).model.clone();
        let profile = mumbl_asr::MODEL_PROFILES.iter().find(|p| p.name == model);
        let name = profile.map_or(model.as_str(), |p| p.label);
        let state = self.settings_cache.models().availability(&model, &model);
        let missing = state == Availability::Missing;
        let detail = match (state, profile) {
            (Availability::Selected, Some(_))
                if self.shared.model_load_failed.load(Ordering::SeqCst) =>
            {
                "Open All models to verify or repair this model.".to_owned()
            }
            (Availability::Checking, _) => "Checking local models…".to_string(),
            (Availability::Missing, Some(p)) if self.settings_cache.target == Some(p.name) => {
                ui.ctx().request_repaint_after(Duration::from_millis(500));
                let bytes = mumbl_asr::model_path(p.name)
                    .with_added_extension("partial")
                    .metadata()
                    .map_or(0, |m| m.len());
                format!(
                    "Downloading… {} MB of {}",
                    bytes / 1_000_000,
                    p.approximate_size
                )
            }
            (Availability::Missing, Some(p)) => format!("{name} · {}", p.approximate_size),
            (Availability::Missing, None) => format!("{name} is not installed."),
            (_, None) => name.to_owned(),
            _ => String::new(),
        };
        let width = if missing { 218. } else { 162. };
        row(ui, Some(Icon::Wave), "Speech model", &detail, width, |ui| {
            if let (true, Some(p)) = (missing, profile) {
                let busy = self.settings_cache.target.is_some()
                    || phase_busy(lock(&self.shared.machine).phase());
                let action = if self.settings_cache.target == Some(p.name) {
                    "Working…"
                } else {
                    "Download"
                };
                if primary_button(ui, action, !busy).clicked() {
                    self.request_model(p.name, model::Action::Install);
                }
            }
            let response = value_button(
                ui,
                "All models",
                if missing || profile.is_none() {
                    "All models"
                } else {
                    name
                },
                Icon::Chevron,
            )
            .on_hover_text("All models");
            self.focus_destination(Destination::Model, &response);
            if response.clicked() {
                self.navigate(SettingsPage::AllModels);
            }
        });
    }
}

pub(crate) fn picker<'a, T: PartialEq>(
    response: &Response,
    width: f32,
    current: &mut T,
    options: impl IntoIterator<Item = (T, &'a str)>,
) {
    // A popup is its own egui layer. Disabling the trigger doesn't disable an
    // already open popup, for example when an English-only model finishes loading.
    if !response.enabled() {
        egui::Popup::close_id(&response.ctx, egui::Popup::default_response_id(response));
        return;
    }
    let popup = egui::Popup::menu(response)
        .style(|style: &mut egui::Style| {
            apply_settings_style(style);
            style.spacing.button_padding = egui::vec2(10., 7.);
            style.visuals.selection.bg_fill = theme::ACCENT.gamma_multiply(0.22);
        })
        .frame(
            egui::Frame::popup(&response.ctx.style_of(egui::Theme::Dark))
                .stroke(egui::Stroke::new(1., theme::FIELD_HOVER))
                .fill(theme::CARD)
                .inner_margin(7)
                .corner_radius(9),
        )
        .sense(egui::Sense::CLICK)
        .width(width);
    let opened = response.clicked();
    let was_open = popup.is_open();
    let id = popup.get_id();
    popup.show(|ui| {
        ui.set_width(width - 16.);
        ui.spacing_mut().item_spacing.y = 3.;
        let mut scroll = egui::ScrollArea::vertical().max_height(235.);
        if opened {
            scroll = scroll.vertical_scroll_offset(0.);
        }
        scroll.show(ui, |ui| {
            ui.set_width(ui.available_width());
            // egui's spatial focus search can otherwise select a button
            // underneath the popup. Keep arrow navigation within this list.
            let mut choices = Vec::new();
            let mut selected = 0;
            for (value, label) in options {
                let active = *current == value;
                if active {
                    selected = choices.len();
                }
                let choice = ui.add(
                    egui::Button::selectable(active, egui::RichText::new(label).size(13.))
                        .corner_radius(5)
                        .wrap()
                        .min_size(egui::vec2(ui.available_width(), 32.)),
                );
                focus_ring(ui, &choice, 5);
                if choice.clicked() {
                    *current = value;
                    ui.close();
                    return;
                }
                choices.push(choice);
            }
            let focused = choices.iter().position(Response::has_focus);
            let index = focused.unwrap_or(selected);
            let key = ui.input_mut(|i| {
                [
                    egui::Key::ArrowUp,
                    egui::Key::ArrowDown,
                    egui::Key::ArrowLeft,
                    egui::Key::ArrowRight,
                    egui::Key::Home,
                    egui::Key::End,
                ]
                .into_iter()
                .find(|k| i.consume_key(egui::Modifiers::NONE, *k))
            });
            let last = choices.len().saturating_sub(1);
            let next = match key {
                Some(egui::Key::ArrowUp) => index.saturating_sub(1),
                Some(egui::Key::ArrowDown) => (index + 1).min(last),
                Some(egui::Key::Home) => 0,
                Some(egui::Key::End) => last,
                _ => index,
            };
            // The first pass sizes a new popup before it can take focus.
            if (opened || focused.is_none() || key.is_some())
                && let Some(choice) = choices.get(next)
            {
                ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
                choice.request_focus();
                choice.scroll_to_me(None);
            }
        });
        if ui.input(|i| i.key_pressed(egui::Key::Tab)) {
            ui.close();
        }
    });
    if was_open
        && !egui::Popup::is_id_open(&response.ctx, id)
        && !response.ctx.input(|i| i.key_pressed(egui::Key::Tab))
    {
        response.request_focus();
    }
}

fn mode_hint(mode: mumbl_core::ShortcutMode, cancel: &str) -> String {
    use mumbl_core::ShortcutMode::*;
    match mode {
        Hold => "Release the keys to finish.".into(),
        Tap => format!("Tap to start or finish. {cancel} cancels."),
        HoldOrDoubleTap => format!("Double-tap for hands-free. {cancel} cancels."),
        DoubleTapOnly => "Double-tap to start, press to finish.".into(),
    }
}
