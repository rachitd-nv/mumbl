use super::*;
use crate::input::{HotkeyCapture, HotkeySlot};
use egui::{Response, Ui};

/// Room for a shortcut, and for Reset once it was changed. The same while it
/// records, so the row stays put; more than 150 would stack in a small window.
fn hotkey_width(changed: bool) -> f32 {
    if changed { 220. } else { 150. }
}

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
                let hint = "Click the shortcut to change it.";
                self.hotkey_row(ui, HotkeySlot::Dictation, title, hint);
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
                    "Skips cleanup, replacements and Transforms.",
                );
                rule(ui);
                self.hotkey_row(
                    ui,
                    HotkeySlot::Cancel,
                    "Cancel recording",
                    "Drops the take. For Hold mode, see Audio.",
                );
            });
        });
    }

    /// A shortcut whose value button records a new one in place.
    fn hotkey_row(&mut self, ui: &mut Ui, slot: HotkeySlot, title: &str, hint: &str) {
        let recording = lock(&self.shared.hotkey_capture)
            .as_ref()
            .is_some_and(|capture| capture.slot == slot);
        if recording {
            self.record_hotkey_row(ui, slot, title);
            return;
        }
        let (current, default) = {
            let config = lock(&self.shared.config);
            (slot.get(&config), slot.get(&UserConfig::default()))
        };
        const CONFIRM: Duration = Duration::from_secs(2);
        let saved = self
            .settings_cache
            .hotkey_saved
            .filter(|(saved, _)| *saved == slot)
            .and_then(|(_, at)| CONFIRM.checked_sub(at.elapsed()));
        if let Some(left) = saved {
            ui.ctx().request_repaint_after(left);
        }
        let desktop = self.settings_cache.desktop();
        let x11 = (desktop.report.as_ref()).is_none_or(|report| report.session_type == "x11");
        let checked = current.map_or(Ok(()), |hotkey| crate::input::check_saved(hotkey, x11));
        let detail = match &checked {
            Err(problem) => (problem.as_str(), theme::DANGER),
            Ok(()) if saved.is_some() => ("Saved.", theme::MUTED),
            Ok(()) => (hint, theme::MUTED),
        };
        let label = current.map_or_else(|| "Not set".into(), |hotkey| hotkey.label());
        let changed = current != default;
        let resets = changed && saved.is_none();
        let (mut record, mut reset) = (false, false);
        let width = hotkey_width(changed);
        row_with(ui, Some(Icon::Keyboard), title, detail, width, |ui| {
            let name = format!("{title} shortcut");
            record = value_button(ui, &name, &label, Icon::Keyboard).clicked();
            if saved.is_some() {
                status_mark(ui, true);
            }
            if resets {
                let text = if default.is_some() { "Reset" } else { "Clear" };
                reset = subtle_button(ui, text).clicked();
            }
        });
        if record || (reset && !self.set_hotkey(slot, default)) {
            let mut capture = HotkeyCapture::new(slot);
            if let Some(default) = default.filter(|_| reset) {
                // The default is taken now; the row says by what.
                (capture.modifiers, capture.key) = (default.modifiers(), default.key());
                capture.done = true;
            }
            *lock(&self.shared.hotkey_capture) = Some(capture);
            ui.ctx().request_repaint();
        }
    }

    /// The same row while it listens: the value follows the keys, and a
    /// shortcut that works is saved once they are let go.
    fn record_hotkey_row(&mut self, ui: &mut Ui, slot: HotkeySlot, title: &str) {
        let focused = ui.input(|i| i.focused);
        let (modifiers, key, done, started, cancelled) = {
            let mut capture = lock(&self.shared.hotkey_capture);
            let Some(capture) = capture.as_mut() else {
                return;
            };
            capture.shown(focused);
            (
                capture.modifiers,
                capture.key,
                capture.done,
                capture.started(),
                capture.cancelled,
            )
        };
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        let (width, allowed) = {
            let config = lock(&self.shared.config);
            let changed = slot.get(&config) != slot.get(&UserConfig::default());
            let allowed = mumbl_core::Hotkey::new(modifiers, key).and_then(|hotkey| {
                let (mut next, mut previous) = (config.clone(), config.clone());
                slot.set(&mut next, Some(hotkey));
                if slot.get(&config) == Some(hotkey) {
                    // Pressed again, so it is judged like any other.
                    slot.set(&mut previous, None);
                }
                crate::input::check_hotkeys(&next, &previous).map(|()| hotkey)
            });
            (hotkey_width(changed), allowed)
        };
        // Two modifiers may be the start of a longer shortcut, so they are
        // judged only once let go.
        let problem = allowed
            .as_ref()
            .err()
            .filter(|_| started && (done || key.is_some()));
        let detail = match problem {
            Some(problem) => (problem.as_str(), theme::DANGER),
            None if !focused => ("Click here to go on.", theme::MUTED),
            None if !started => ("Escape cancels.", theme::MUTED),
            None if allowed.is_err() => ("Add another key.", theme::MUTED),
            None => ("Let go to save.", theme::MUTED),
        };
        let names: Vec<_> = mumbl_core::hotkey::names(modifiers, key).collect();
        let mut value = names.join(" + ");
        if !started {
            value = "Press keys…".into();
        } else if !done && names.len() == 1 && key.is_none() {
            value += " + …";
        }
        let color = if problem.is_some() {
            theme::DANGER
        } else if !started || !focused {
            theme::MUTED
        } else {
            theme::ACCENT_TEXT
        };
        let outline = if problem.is_some() {
            theme::DANGER
        } else {
            theme::ACCENT_TEXT
        };
        // Alt+Tab goes to another window, and the reason still shows.
        let live = (focused || problem.is_some()).then_some(outline);
        let mut close = cancelled;
        let top = ui.cursor().min;
        let icon = Some(Icon::Keyboard);
        row_with(ui, icon, title, detail, width, |ui| {
            let name = format!("{title} shortcut");
            close |= live_value_button(ui, &name, (&value, color), Icon::Close, live)
                .on_hover_text("Keep the current shortcut")
                .clicked();
        });
        // Like leaving a text field: a click anywhere else ends it.
        let row =
            egui::Rect::from_min_max(top, egui::pos2(ui.max_rect().right(), ui.cursor().top()));
        close |= ui.input(|i| {
            i.pointer.primary_pressed()
                && i.pointer.interact_pos().is_some_and(|at| !row.contains(at))
        });
        if close {
            self.stop_recording_hotkey();
        } else if let Ok(hotkey) = allowed
            && done
            // Saved before the recorder goes; the listener reads in that order.
            && self.set_hotkey(slot, Some(hotkey))
        {
            self.stop_recording_hotkey();
            ui.ctx().request_repaint();
        }
    }

    /// False when another shortcut is in the way.
    fn set_hotkey(&mut self, slot: HotkeySlot, hotkey: Option<mumbl_core::Hotkey>) -> bool {
        let mut free = true;
        let saved = self.edit_config(|c| {
            let mut next = c.clone();
            slot.set(&mut next, hotkey);
            free = crate::input::check_hotkeys(&next, c).is_ok();
            if free {
                *c = next;
            }
        });
        self.settings_cache.hotkey_saved = (saved && free).then(|| (slot, Instant::now()));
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
