//! Hover actions drawn inside the overlay's native window, including labels.
use crate::overlay::{MumblApp, OverlayMode};
use crate::session::lock;
use crate::settings::{apply_settings_style, theme};
use eframe::egui;
use std::{sync::atomic::Ordering, time::Duration};

const LEAVE_GRACE: Duration = Duration::from_millis(180);

impl MumblApp {
    pub(crate) fn start_mouse_recording(&mut self) {
        match self.shared.start_recording() {
            Ok(()) => {
                // The X11 listener catches release even outside the overlay.
                if std::env::var("XDG_SESSION_TYPE").ok().as_deref() != Some("wayland")
                    && self.shared.push_to_talk_ready.load(Ordering::SeqCst)
                {
                    self.shared
                        .mouse_release_pending
                        .store(true, Ordering::SeqCst);
                } else {
                    self.mouse_recording = true;
                }
            }
            Err(error) => self.shared.set_error(format!("{error:#}")),
        }
    }

    /// Keep the microphone over the idle dash so hovering never moves the
    /// hold-to-talk target out from under the user's pointer.
    pub(crate) fn hover_toolbar(&mut self, ui: &mut egui::Ui, rect: egui::Rect) -> bool {
        let toolbar = egui::Rect::from_center_size(rect.center(), egui::vec2(184.0, 42.0));
        let idle = egui::Rect::from_center_size(rect.center(), OverlayMode::Idle.size());
        let hovered = ui.input(|input| {
            input.pointer.hover_pos().is_some_and(|pos| {
                if self.hover_expanded {
                    toolbar.expand(2.0)
                } else {
                    idle
                }
                .contains(pos)
            })
        });
        if hovered {
            self.hover_expanded = true;
            self.hover_left_at = None;
        } else if self.hover_expanded {
            let left = *self
                .hover_left_at
                .get_or_insert_with(std::time::Instant::now);
            if left.elapsed() >= LEAVE_GRACE {
                self.hover_expanded = false;
                self.hover_left_at = None;
            } else {
                ui.ctx()
                    .request_repaint_after(LEAVE_GRACE.saturating_sub(left.elapsed()));
            }
        }
        if !self.hover_expanded {
            return false;
        }
        if let Some(shape) = &mut self.input_shape {
            shape.apply(toolbar, ui.ctx().pixels_per_point());
        }
        let c = toolbar.center();
        let buttons = [
            (
                "Scratchpad",
                egui::Rect::from_center_size(c + egui::vec2(-72.0, 0.0), egui::vec2(40.0, 40.0)),
            ),
            (
                "Hold to dictate",
                egui::Rect::from_center_size(c, egui::vec2(88.0, 40.0)),
            ),
            (
                "Transforms",
                egui::Rect::from_center_size(c + egui::vec2(72.0, 0.0), egui::vec2(40.0, 40.0)),
            ),
        ];
        for (index, (label, button)) in buttons.into_iter().enumerate() {
            let response = ui.interact(button, ui.id().with(label), egui::Sense::click());
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
            let painter = ui.painter();
            let fill = if response.hovered() {
                egui::Color32::from_rgb(48, 49, 53)
            } else {
                egui::Color32::from_rgb(12, 13, 16)
            };
            painter.rect_filled(button, egui::CornerRadius::same(20), fill);
            painter.rect_stroke(
                button,
                egui::CornerRadius::same(20),
                egui::Stroke::new(
                    1.0,
                    egui::Color32::from_gray(if response.hovered() { 110 } else { 60 }),
                ),
                egui::StrokeKind::Inside,
            );
            if index == 2 {
                let mode = lock(&self.shared.config).transforms.mode;
                painter.text(
                    button.center(),
                    egui::Align2::CENTER_CENTER,
                    if mode == mumbl_core::TransformMode::Polish {
                        "PL"
                    } else {
                        "PR"
                    },
                    egui::FontId::proportional(14.0),
                    egui::Color32::WHITE,
                );
            } else {
                paint_icon(painter, button.center(), index);
            }
            if response.hovered() {
                // Native tooltips cannot escape this transparent window. Draw
                // the label explicitly in its reserved upper margin instead.
                let font = egui::FontId::proportional(14.0);
                let text = painter.layout_no_wrap(label.to_owned(), font, egui::Color32::WHITE);
                let size = text.size() + egui::vec2(24.0, 14.0);
                let x = button.center().x.clamp(
                    ui.max_rect().left() + size.x / 2.0 + 2.0,
                    ui.max_rect().right() - size.x / 2.0 - 2.0,
                );
                let bubble =
                    egui::Rect::from_center_size(egui::pos2(x, toolbar.top() - 22.0), size);
                painter.rect_filled(
                    bubble,
                    egui::CornerRadius::same(18),
                    egui::Color32::from_rgb(8, 9, 11),
                );
                painter.rect_stroke(
                    bubble,
                    egui::CornerRadius::same(18),
                    egui::Stroke::new(1.0, egui::Color32::from_gray(60)),
                    egui::StrokeKind::Inside,
                );
                painter.galley(
                    bubble.center() - text.size() / 2.0,
                    text,
                    egui::Color32::WHITE,
                );
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                if ui.input(|input| input.pointer.button_pressed(egui::PointerButton::Secondary)) {
                    self.open_settings(ui.ctx());
                }
            }
            match index {
                0 if response.clicked() => {
                    self.scratchpad_open = true;
                    self.scratchpad_focus = true;
                    ui.ctx().request_repaint();
                }
                1 if response.hovered()
                    && ui.input(|input| {
                        input.pointer.button_pressed(egui::PointerButton::Primary)
                    }) =>
                {
                    self.start_mouse_recording();
                }
                2 if response.clicked() => {
                    self.transform_menu_open = !self.transform_menu_open;
                    ui.ctx().request_repaint();
                }
                _ => {}
            }
        }
        true
    }

    pub(crate) fn scratchpad_ui(&mut self, ctx: &egui::Context) {
        if let Some(job) = &self.scratchpad_job {
            match job.receiver.try_recv() {
                Ok(result) => {
                    self.scratchpad_job = None;
                    self.scratchpad_focus |= crate::transforms::apply_scratchpad_result(
                        result,
                        &mut self.scratchpad_text,
                        &mut self.scratchpad_undo,
                        &mut self.scratchpad_error,
                    );
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100))
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.scratchpad_job = None;
                    self.scratchpad_error =
                        Some("Transform stopped. Original text retained.".into());
                }
            }
        }
        if !self.scratchpad_open {
            return;
        }
        let viewport = egui::ViewportId::from_hash_of("mumbl-scratchpad");
        let close = ctx.show_viewport_immediate(
            viewport,
            egui::ViewportBuilder::default()
                .with_title("Mumbl Scratchpad")
                .with_icon(crate::icon::app_icon())
                .with_app_id("io.mumbl.Mumbl")
                .with_inner_size([560.0, 420.0])
                .with_min_inner_size([360.0, 260.0])
                .with_transparent(false)
                .with_taskbar(true),
            |ui, _class| {
                if ui.input(|input| input.viewport().close_requested()) {
                    ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::CancelClose);
                    return true;
                }
                apply_settings_style(ui.style_mut());
                egui::CentralPanel::default()
                    .frame(egui::Frame::new().fill(theme::WINDOW).inner_margin(18))
                    .show(ui, |ui| {
                        ui.heading("Scratchpad");
                        ui.label(
                            "Write here or dictate with Super + Ctrl. Kept until you quit Mumbl.",
                        );
                        ui.add_space(10.0);
                        let busy = self.scratchpad_job.is_some();
                        ui.add_enabled_ui(!busy, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add_enabled(
                                        !self.scratchpad_text.is_empty(),
                                        egui::Button::new("Copy all"),
                                    )
                                    .clicked()
                                {
                                    if let Err(error) =
                                        mumbl_platform::copy_text(&self.scratchpad_text)
                                    {
                                        self.shared.set_error(format!("{error:#}"));
                                    }
                                    self.scratchpad_focus = true;
                                }
                                let latest = lock(&self.shared.history)
                                    .last()
                                    .map(|entry| entry.text.clone());
                                if ui
                                    .add_enabled(
                                        latest.is_some(),
                                        egui::Button::new("Insert last transcript"),
                                    )
                                    .clicked()
                                {
                                    if !self.scratchpad_text.is_empty() {
                                        self.scratchpad_text.push_str("\n\n");
                                    }
                                    self.scratchpad_text.push_str(&latest.unwrap_or_default());
                                    self.scratchpad_focus = true;
                                }
                            });
                        });
                        ui.horizontal_wrapped(|ui| {
                            let mode = lock(&self.shared.config).transforms.mode;
                            if ui
                                .add_enabled(
                                    !busy && !self.scratchpad_text.trim().is_empty(),
                                    egui::Button::new(mode.label()),
                                )
                                .clicked()
                            {
                                self.start_scratchpad_transform(ctx);
                            }
                            if ui
                                .add_enabled(
                                    !busy && self.scratchpad_undo.is_some(),
                                    egui::Button::new("Undo transform"),
                                )
                                .clicked()
                            {
                                self.scratchpad_text =
                                    self.scratchpad_undo.take().unwrap_or_default();
                                self.scratchpad_error = None;
                                self.scratchpad_focus = true;
                            }
                            if ui.button("Transforms…").clicked() {
                                self.transform_menu_open = true;
                            }
                            if busy {
                                ui.spinner();
                            }
                        });
                        if let Some(error) = &self.scratchpad_error {
                            ui.colored_label(theme::DANGER, error);
                        }
                        ui.add_space(10.0);
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            let editor = ui
                                .add_enabled_ui(!busy, |ui| {
                                    ui.add_sized(
                                        ui.available_size(),
                                        egui::TextEdit::multiline(&mut self.scratchpad_text)
                                            .hint_text("Start writing or speaking…")
                                            .desired_width(f32::INFINITY),
                                    )
                                })
                                .inner;
                            if self.scratchpad_focus {
                                editor.request_focus();
                                self.scratchpad_focus = false;
                            }
                        });
                    });
                false
            },
        );
        if close {
            self.scratchpad_open = false;
        }
    }
}

fn paint_icon(painter: &egui::Painter, center: egui::Pos2, icon: usize) {
    let stroke = egui::Stroke::new(1.8, egui::Color32::WHITE);
    let p = |x, y| center + egui::vec2(x, y);
    match icon {
        0 => {
            let page = egui::Rect::from_center_size(center, egui::vec2(15.0, 17.0));
            painter.rect_stroke(
                page,
                egui::CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.line_segment([p(-4.0, -3.0), p(4.0, -3.0)], stroke);
            painter.line_segment([p(-4.0, 1.0), p(3.0, 1.0)], stroke);
            painter.line_segment([p(-4.0, 5.0), p(0.0, 5.0)], stroke);
        }
        1 => {
            painter.rect_filled(
                egui::Rect::from_center_size(p(0.0, -3.0), egui::vec2(7.0, 14.0)),
                egui::CornerRadius::same(4),
                egui::Color32::WHITE,
            );
            painter.add(egui::Shape::line(
                vec![
                    p(-7.0, -2.0),
                    p(-7.0, 3.0),
                    p(-5.0, 6.0),
                    p(0.0, 8.0),
                    p(5.0, 6.0),
                    p(7.0, 3.0),
                    p(7.0, -2.0),
                ],
                stroke,
            ));
            painter.line_segment([p(0.0, 8.0), p(0.0, 12.0)], stroke);
        }
        _ => {
            painter.circle_stroke(center, 6.0, stroke);
            painter.circle_stroke(center, 2.0, stroke);
            for index in 0..8 {
                let angle = index as f32 * std::f32::consts::TAU / 8.0;
                let dir = egui::vec2(angle.cos(), angle.sin());
                painter.line_segment([center + dir * 7.0, center + dir * 10.0], stroke);
            }
        }
    }
}
