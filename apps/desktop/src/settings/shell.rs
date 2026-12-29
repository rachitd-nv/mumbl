use super::*;
use egui::{
    Align, Color32, FontId, Key, Layout, Rect, RichText, Sense, Stroke, TextStyle, Ui, UiBuilder,
    vec2,
};

const NAV: f32 = 196.;
const MAX_CONTENT_WIDTH: f32 = 800.;
const HEADER: f32 = 56.;

fn child(ui: &mut Ui, rect: Rect) -> Ui {
    ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    )
}

/// The centred column that page content and messages share.
fn column(ui: &Ui) -> Rect {
    let area = ui.available_rect_before_wrap();
    let width = (area.width() - 30.).min(MAX_CONTENT_WIDTH);
    let left = area.left() + (area.width() - width) / 2.;
    Rect::from_x_y_ranges(left..=left + width, area.y_range())
}

// Reading the focused widget's response on a pointer click can cancel focus
// handed off by a different control (for instance, clearing a search).
pub(super) fn follow_keyboard_focus(ui: &Ui) {
    if !ui.input(|i| i.pointer.any_click())
        && let Some(id) = ui.memory(|m| m.focused())
        && let Some(response) = ui.ctx().read_response(id)
        && response.gained_focus()
        && response.layer_id == ui.layer_id()
        && ui.min_rect().contains(response.rect.center())
    {
        response.scroll_to_me(None);
    }
}

impl MumblApp {
    pub(crate) fn navigate(&mut self, page: SettingsPage) {
        if self.settings_page == page {
            return;
        }
        if self.settings_page == SettingsPage::Output {
            self.flush_vocabulary();
        }
        if self.settings_page == SettingsPage::History {
            self.history_clear_armed = None;
            self.history_rewrite_job = None;
            self.pending_history_rewrite = None;
            self.settings_cache.history_epoch += 1;
        }
        self.settings_cache.focus = None;
        self.settings_cache.more_models = false;
        self.stop_recording_hotkey();
        // Leaving the onboarding closes its microphone.
        self.settings_cache.onboarding = None;
        self.shared.onboarding_active.store(false, Ordering::SeqCst);
        self.settings_page = page;
    }

    pub(super) fn go_to(&mut self, destination: Destination) {
        self.navigate(SettingsPage::Dictation);
        self.settings_cache.focus = Some(destination);
    }

    pub(crate) fn close_settings(&mut self) {
        self.flush_vocabulary();
        self.history_clear_armed = None;
        self.history_rewrite_job = None;
        self.pending_history_rewrite = None;
        self.ollama_model_query.clear();
        self.settings_cache.pending_copy = None;
        self.settings_cache.last_copy = None;
        self.settings_cache.vocabulary_file_done = None;
        self.stop_recording_hotkey();
        self.history_query.clear();
        self.history_limit = crate::overlay::HISTORY_PAGE;
        self.settings_cache.history_epoch += 1;
        self.settings_cache.focus = None;
        self.settings_cache.onboarding = None;
        self.shared.onboarding_active.store(false, Ordering::SeqCst);
        if !lock(&self.settings_cache.dropped).busy {
            lock(&self.settings_cache.dropped).message.clear();
        }
        self.settings_cache.refresh();
        self.settings_open = false;
    }

    pub(crate) fn settings_ui(&mut self, ui: &mut Ui, ctx: &egui::Context, phase: SessionPhase) {
        // egui treats repeated Enter and Space as new button clicks. A held key
        // must never confirm its own Clear all action or toggle retention twice.
        // Text input and arrow-key navigation continue to receive their own events.
        // Keys pressed for a shortcut recorder must not work the page.
        let recording_hotkey = lock(&self.shared.hotkey_capture).is_some();
        ui.input_mut(|input| {
            input.events.retain(|event| match event {
                egui::Event::Key { .. } | egui::Event::Text(_) if recording_hotkey => false,
                egui::Event::Key {
                    key: Key::Enter | Key::Space,
                    repeat: true,
                    ..
                } => false,
                _ => true,
            });
        });
        self.poll_copy(ctx);
        self.poll_history_rewrite(ctx);
        let style = ui.style_mut();
        apply_settings_style(style);
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(13.));
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(18., crate::fonts::semibold()),
        );
        style
            .text_styles
            .insert(TextStyle::Monospace, FontId::monospace(12.));
        style.spacing.button_padding = vec2(10., 5.);
        style.spacing.item_spacing = vec2(8., 0.);
        style.visuals.window_fill = theme::CARD;
        ui.painter().rect_filled(ui.max_rect(), 0., theme::WINDOW);
        self.settings_cache
            .update(ctx, &self.shared, self.settings_page);
        if self.settings_page == SettingsPage::Setup {
            // The onboarding takes the whole window: no sidebar or header.
            self.settings_onboarding(ui, phase);
            return;
        }
        let page = self.settings_page;
        let comparing = page == SettingsPage::AllModels;
        if comparing {
            ui.disable();
        } else {
            self.accept_dropped_files(ui);
        }
        let rect = ui.max_rect();
        let mut nav = rect;
        nav.max.x = nav.left() + NAV;
        self.sidebar(&mut child(ui, nav.shrink2(vec2(10., 12.))));
        let mut pane = rect.shrink(8.);
        pane.min.x = nav.right();
        ui.painter().rect(
            pane,
            9.,
            theme::SIDEBAR,
            Stroke::new(1., theme::CARD_STROKE),
            egui::StrokeKind::Inside,
        );
        let side = ((pane.width() - MAX_CONTENT_WIDTH) / 2.).max(16.);
        let mut head = pane.shrink2(vec2(side, 0.));
        head.max.y = head.top() + HEADER;
        let mut header = ui.new_child(
            UiBuilder::new()
                .max_rect(head)
                .layout(Layout::left_to_right(Align::Center)),
        );
        header.heading(if comparing {
            SettingsPage::Dictation.title()
        } else {
            page.title()
        });
        let reveal_error = header
            .with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.status_ui(ui, phase)
            })
            .inner;
        let y = head.bottom();
        ui.painter()
            .hline(pane.x_range(), y, Stroke::new(1., theme::CARD_STROKE));
        if phase == SessionPhase::Recording {
            let loudness = lock(&self.shared.recorder)
                .as_ref()
                .map_or(0., mumbl_audio::Recorder::loudness);
            ui.painter().hline(
                pane.left()..=pane.left() + pane.width() * loudness.clamp(0., 1.),
                y,
                Stroke::new(3., theme::ACCENT_TEXT),
            );
            ctx.request_repaint_after(Duration::from_millis(66));
        }
        let mut body = pane.shrink(1.);
        body.min.y = y + 1.;
        // Messages dock under the page and shorten its scroll area, so they never
        // move its controls. Drawn even when empty to keep the page's IDs stable.
        let height_id = egui::Id::new("settings-messages-height");
        let height = ctx.data(|d| d.get_temp(height_id)).unwrap_or(0f32);
        let limit = body.height() / 2.;
        let top = body.left_bottom() - vec2(0., height);
        let area = Rect::from_min_size(top, vec2(body.width(), limit));
        let mut messages = child(ui, area);
        let message_focused =
            !comparing && self.messages_ui(&mut messages, phase, page, limit, reveal_error);
        let measured = messages.min_rect().height();
        body.max.y -= measured;
        if measured != height {
            ctx.data_mut(|d| d.insert_temp(height_id, measured));
            ctx.request_discard("Measure the Settings messages before painting");
        }
        let mut body_ui = child(ui, body);
        body_ui.set_clip_rect(body);
        egui::ScrollArea::vertical()
            .id_salt(("settings-body", page))
            .auto_shrink([false, false])
            .show_viewport(&mut body_ui, |ui, viewport| {
                let area = column(ui);
                let width = area.width();
                let mut content = child(ui, area);
                let navigating = self.settings_cache.focus.is_some();
                content.push_id(page, |ui| {
                    ui.set_width(width);
                    ui.add_space(16.);
                    match page {
                        SettingsPage::Dictation | SettingsPage::AllModels => {
                            self.settings_dictation(ui)
                        }
                        SettingsPage::Audio => self.settings_audio(ui),
                        SettingsPage::Output => self.settings_output(ui),
                        SettingsPage::Transforms => self.settings_transforms(ui),
                        SettingsPage::History => self.settings_history(ui),
                        SettingsPage::Diagnostics => self.settings_diagnostics(ui, phase),
                        SettingsPage::Setup => {}
                    }
                    ui.add_space(20.);
                });
                ui.advance_cursor_after_rect(content.min_rect());
                // When a message goes from a page scrolled to its end, blank space
                // stands in for the strip until scrolled past, so nothing moves down.
                // A page that itself got shorter moves anyway, so it lets go.
                let hold_id = egui::Id::new(("settings-messages-hold", page));
                let used = content.min_rect().height();
                let (hold, last) = ctx.data(|d| d.get_temp(hold_id)).unwrap_or((0f32, used));
                let hold = if used < last {
                    0.
                } else {
                    (hold + (height - measured).max(0.))
                        .min(viewport.max.y - used)
                        .max(0.)
                };
                ctx.data_mut(|d| d.insert_temp(hold_id, (hold, used)));
                ui.add_space(hold);
                // A focused Dismiss sits over the page's hidden rows; don't scroll to it.
                if !navigating && !message_focused {
                    follow_keyboard_focus(&content);
                }
            });
        if comparing {
            self.settings_model(ui, phase);
        }
        if !comparing && ui.input(|i| !i.raw.hovered_files.is_empty()) {
            ui.painter()
                .rect_filled(rect, 0., theme::WINDOW.gamma_multiply(0.9));
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Drop a recording to write its transcript beside it",
                FontId::proportional(16.),
                theme::TEXT,
            );
        }
        if self.settings_page != page {
            ctx.request_repaint();
        }
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.add_space(4.);
            let icon = app_icon_texture(ui.ctx());
            ui.add(egui::Image::new(&icon).fit_to_exact_size(vec2(32., 32.)));
            ui.label(
                RichText::new("Mumbl")
                    .size(16.)
                    .family(crate::fonts::semibold()),
            );
        });
        ui.add_space(20.);
        for (index, page) in SettingsPage::ALL.into_iter().enumerate() {
            if page == SettingsPage::Diagnostics {
                ui.add_space(10.);
                hairline(ui);
                ui.add_space(4.);
            }
            let selected = self.settings_page == page
                || (self.settings_page == SettingsPage::AllModels
                    && page == SettingsPage::Dictation);
            let icon = match page {
                SettingsPage::Dictation | SettingsPage::AllModels => Icon::Wave,
                SettingsPage::Audio => Icon::Mic,
                SettingsPage::Output => Icon::Text,
                SettingsPage::Transforms => Icon::Sparkle,
                SettingsPage::History => Icon::History,
                SettingsPage::Diagnostics | SettingsPage::Setup => Icon::Pulse,
            };
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.), Sense::hover());
            let id = ui.make_persistent_id(("nav", page));
            let response = ui
                .interact(rect, id, Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::SelectableLabel,
                    true,
                    selected,
                    page.title(),
                )
            });
            if selected || response.hovered() {
                ui.painter().rect_filled(
                    rect,
                    6.,
                    if selected {
                        theme::ACCENT.gamma_multiply(0.18)
                    } else {
                        theme::SIDEBAR
                    },
                );
            }
            let foreground = if selected || response.hovered() {
                theme::TEXT
            } else {
                theme::MUTED
            };
            icons::draw(
                ui.painter(),
                rect.left_center() + vec2(18., 0.),
                icon,
                if selected {
                    theme::ACCENT_TEXT
                } else {
                    theme::MUTED
                },
            );
            let font = if selected {
                FontId::new(13., crate::fonts::semibold())
            } else {
                FontId::proportional(13.)
            };
            ui.painter().text(
                rect.left_center() + vec2(36., 0.),
                egui::Align2::LEFT_CENTER,
                page.title(),
                font,
                foreground,
            );
            focus_ring(ui, &response, 6);
            if response.clicked() {
                self.navigate(page);
            }
            if response.has_focus() {
                let next = ui.input_mut(|input| {
                    if input.consume_key(egui::Modifiers::NONE, Key::ArrowDown) {
                        Some((index + 1) % SettingsPage::ALL.len())
                    } else if input.consume_key(egui::Modifiers::NONE, Key::ArrowUp) {
                        Some((index + SettingsPage::ALL.len() - 1) % SettingsPage::ALL.len())
                    } else {
                        None
                    }
                });
                if let Some(next) = next {
                    let next = SettingsPage::ALL[next];
                    let next_id = ui.make_persistent_id(("nav", next));
                    ui.memory_mut(|m| {
                        m.move_focus(egui::FocusDirection::None);
                        m.request_focus(next_id);
                    });
                    self.navigate(next);
                    ui.ctx().request_repaint();
                }
            }
            ui.add_space(3.);
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            let (rect, quit) =
                ui.allocate_exact_size(vec2(ui.available_width(), 32.), Sense::click());
            quit.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Quit Mumbl")
            });
            let color = if quit.hovered() {
                theme::TEXT
            } else {
                theme::MUTED
            };
            icons::draw(
                ui.painter(),
                rect.left_center() + vec2(18., 0.),
                Icon::Quit,
                color,
            );
            ui.painter().text(
                rect.left_center() + vec2(36., 0.),
                egui::Align2::LEFT_CENTER,
                "Quit Mumbl",
                FontId::proportional(13.),
                color,
            );
            focus_ring(ui, &quit, 5);
            if quit.clicked() {
                self.flush_vocabulary();
                ui.ctx()
                    .send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
            }
            ui.add_space(8.);
            ui.horizontal(|ui| {
                ui.add_space(10.);
                ui.add(egui::Label::new(muted(build()).size(11.)).wrap());
            });
        });
    }

    /// Errors, notices and busy hints; takes no space when there are none.
    /// True while Dismiss has keyboard focus.
    fn messages_ui(
        &self,
        ui: &mut Ui,
        phase: SessionPhase,
        page: SettingsPage,
        limit: f32,
        reveal_error: bool,
    ) -> bool {
        let busy = phase_busy(phase);
        let dropped = dropped::status(&self.settings_cache.dropped);
        let notice = (*lock(&self.shared.notice))
            .filter(|_| !busy)
            .and_then(|(text, at)| Some((text, Duration::from_secs(6).checked_sub(at.elapsed())?)));
        let next_recording = busy
            && matches!(
                page,
                SettingsPage::Dictation
                    | SettingsPage::Audio
                    | SettingsPage::Output
                    | SettingsPage::Transforms
            );
        let error = lock(&self.shared.error).is_some();
        if !error && dropped.is_none() && notice.is_none() && !next_recording {
            return false;
        }
        let top = ui.max_rect();
        ui.painter().hline(
            top.x_range(),
            top.top(),
            Stroke::new(1., theme::CARD_STROKE),
        );
        egui::ScrollArea::vertical()
            .id_salt("settings-messages")
            .max_height(limit)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let area = column(ui);
                let content = &mut child(ui, area);
                content.set_width(area.width());
                // Nothing else in Settings uses these keys; they do nothing if it all fits.
                let pages = content.input(|i| {
                    i.num_presses(Key::PageUp) as f32 - i.num_presses(Key::PageDown) as f32
                });
                content.scroll_with_delta(vec2(0., pages * limit * 0.8));
                content.add_space(12.);
                let focused = self.alert_ui(content, reveal_error);
                let accent = |text: &str| RichText::new(text).size(13.).color(theme::ACCENT_TEXT);
                if let Some(message) = &dropped {
                    content.add(egui::Label::new(accent(message)).wrap());
                    content.add_space(12.);
                }
                if let Some((message, remaining)) = notice {
                    content.add(egui::Label::new(accent(message)).wrap());
                    content.add_space(12.);
                    content.ctx().request_repaint_after(remaining);
                }
                if next_recording {
                    content.label(muted("Changes apply to your next recording.").size(12.));
                    content.add_space(12.);
                }
                if focused {
                    follow_keyboard_focus(content);
                }
                let used = content.min_rect();
                ui.advance_cursor_after_rect(used);
                focused
            })
            .inner
    }

    /// True while its Dismiss button has keyboard focus.
    pub(super) fn alert_ui(&self, ui: &mut Ui, reveal: bool) -> bool {
        let mut focused = false;
        let error = lock(&self.shared.error).clone();
        if let Some(message) = error {
            let alert = egui::Frame::new()
                .fill(theme::DANGER.gamma_multiply(0.10))
                .inner_margin(12)
                .corner_radius(8)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_top(|ui| {
                        ui.add_sized(
                            [(ui.available_width() - 86.).max(100.), 0.],
                            egui::Label::new(RichText::new(&message).color(theme::TEXT).size(13.))
                                .wrap(),
                        );
                        let dismiss = quiet_button(ui, "Dismiss");
                        focused = dismiss.has_focus();
                        if dismiss.clicked() {
                            let mut current = lock(&self.shared.error);
                            if current.as_deref() == Some(&message) {
                                *current = None;
                            }
                        }
                    });
                });
            if reveal {
                alert.response.scroll_to_me(Some(Align::Min));
            }
            ui.add_space(12.);
        }
        focused
    }

    pub(super) fn status_ui(&self, ui: &mut Ui, phase: SessionPhase) -> bool {
        if phase_busy(phase) && quiet_button(ui, "Cancel").clicked() {
            self.shared.cancel();
        }
        let (label, color) = self.header_status(phase);
        let open = if !phase_busy(phase) && lock(&self.shared.error).is_some() {
            let button = ui.add(
                egui::Button::new(RichText::new("View error").size(12.).color(theme::DANGER))
                    .frame(false),
            );
            focus_ring(ui, &button, 5);
            button.clicked()
        } else {
            ui.label(RichText::new(label).size(12.).color(color));
            false
        };
        let (mark, _) = ui.allocate_exact_size(vec2(7., 7.), Sense::hover());
        ui.painter().circle_filled(mark.center(), 3.5, color);
        open
    }

    pub(super) fn header_status(&self, phase: SessionPhase) -> (String, Color32) {
        if phase == SessionPhase::Recording {
            let elapsed = lock(&self.shared.recorder)
                .as_ref()
                .map_or(0., |r| r.elapsed().as_secs_f32());
            return (format!("Recording  {elapsed:.1} s"), theme::ACCENT_TEXT);
        }
        if phase_busy(phase) {
            return ("Processing".into(), theme::INFO);
        }
        if lock(&self.shared.error).is_some() {
            return ("Failed".into(), theme::DANGER);
        }
        let config = lock(&self.shared.config);
        if self.settings_page == SettingsPage::History {
            return (
                if config.keep_history {
                    "Local history"
                } else {
                    "Session only"
                }
                .into(),
                theme::MUTED,
            );
        }
        if self.settings_cache.target.is_some() {
            return ("Checking model…".into(), theme::INFO);
        }
        match self
            .settings_cache
            .models()
            .availability(&config.model, &config.model)
        {
            Availability::Missing => ("Setup needed".into(), theme::WARN),
            Availability::Checking => ("Checking model…".into(), theme::MUTED),
            _ if self.shared.model_load_failed.load(Ordering::SeqCst) => {
                ("Model unavailable".into(), theme::WARN)
            }
            _ => ("Idle".into(), theme::MUTED),
        }
    }
}

pub(super) fn build() -> &'static str {
    if cfg!(test) {
        "v0.5.3 (4fef240)"
    } else {
        env!("MUMBL_BUILD")
    }
}
