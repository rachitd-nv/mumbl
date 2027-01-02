//! Hover actions drawn inside the overlay's native window, including labels.
use crate::overlay::{MumblApp, OverlayMode};
use crate::palette;
use crate::session::lock;
use crate::settings::{apply_settings_style, theme};
use eframe::egui;
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const LEAVE_GRACE: Duration = Duration::from_millis(180);
/// The surface shared by the overlay's pills, toolbar and labels.
/// rgb(23, 24, 29) at alpha 248, premultiplied.
pub(crate) const PILL: egui::Color32 = egui::Color32::from_rgba_premultiplied(22, 23, 28, 248);

/// A critically damped spring: reversals retain velocity instead of restarting
/// an easing curve. Like the recording clock, long idle frames are capped and
/// the first frame of a new target consumes no stale elapsed time.
pub(crate) struct HoverMotion {
    pub(crate) value: f32,
    velocity: f32,
    target: bool,
    last_tick: Instant,
}

impl HoverMotion {
    pub(crate) fn new() -> Self {
        Self {
            value: 0.0,
            velocity: 0.0,
            target: false,
            last_tick: Instant::now(),
        }
    }
    pub(crate) fn tick(&mut self, target: bool) -> f32 {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        self.advance(target, dt);
        self.value
    }
    fn advance(&mut self, target: bool, dt: f32) {
        let dt = if target != self.target {
            self.target = target;
            0.0
        } else {
            dt.min(0.05)
        };
        let destination = if target { 1.0 } else { 0.0 };
        let omega = 24.0;
        let displacement = self.value - destination;
        let decay = (-omega * dt).exp();
        let step = (self.velocity + omega * displacement) * dt;
        self.value = (destination + (displacement + step) * decay).clamp(0.0, 1.0);
        self.velocity = (self.velocity - omega * step) * decay;
        if (destination - self.value).abs() < 0.001 && self.velocity.abs() < 0.02 {
            self.value = destination;
            self.velocity = 0.0;
        }
    }
    fn in_progress(&self) -> bool {
        (self.value - if self.target { 1.0 } else { 0.0 }).abs() > 0.0 || self.velocity.abs() > 0.0
    }
}

fn smoothstep(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

impl MumblApp {
    pub(crate) fn handle_mic_press(&mut self, ui: &egui::Ui) {
        // A short click can press and release in one frame. Only start a hold
        // if the button is still down after all of this frame's events.
        if !ui.input(|input| input.pointer.primary_pressed() && input.pointer.primary_down()) {
            return;
        }
        match self.shared.start_take(false) {
            Ok(id) => {
                // The window sees its own release, which may already be waiting:
                // a quick click can end while the take starts, before the X11
                // listener is told to expect it.
                self.mouse_recording = Some(id);
                // The X11 listener catches release even outside the overlay.
                if std::env::var("XDG_SESSION_TYPE").ok().as_deref() != Some("wayland")
                    && self.shared.push_to_talk_ready.load(Ordering::SeqCst)
                {
                    self.shared
                        .mouse_release_pending
                        .store(true, Ordering::SeqCst);
                }
            }
            Err(error) => self.shared.set_error(format!("{error:#}")),
        }
    }

    /// Keep the microphone over the idle dash so hovering never moves the
    /// hold-to-talk target out from under the user's pointer.
    pub(crate) fn hover_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        wave_progress: f32,
    ) -> bool {
        let can_interact = self.overlay_mode == OverlayMode::Idle;
        let toolbar = egui::Rect::from_center_size(rect.center(), egui::vec2(184.0, 42.0));
        let idle = egui::Rect::from_center_size(rect.center(), OverlayMode::Idle.size());
        let hovered = can_interact
            && !self.transform_menu_open
            && ui.input(|input| {
                input.pointer.hover_pos().is_some_and(|pos| {
                    if self.hover_expanded || self.hover_motion.value > 0.01 {
                        toolbar.expand2(egui::vec2(4.0, 3.0))
                    } else {
                        idle
                    }
                    .contains(pos)
                })
            });
        if !can_interact {
            self.hover_expanded = false;
            self.hover_left_at = None;
        } else if hovered {
            self.hover_expanded = true;
            self.hover_left_at = None;
        } else if self.hover_expanded {
            let left = *self.hover_left_at.get_or_insert_with(Instant::now);
            if left.elapsed() >= LEAVE_GRACE {
                self.hover_expanded = false;
                self.hover_left_at = None;
            } else {
                ui.ctx()
                    .request_repaint_after(LEAVE_GRACE.saturating_sub(left.elapsed()));
            }
        }
        let t = self.hover_motion.tick(self.hover_expanded);
        if self.hover_motion.in_progress() {
            ui.ctx().request_repaint();
        }
        let c = toolbar.center();
        let side_t = smoothstep(((t - 0.18) / 0.82).clamp(0.0, 1.0));
        let side_size = egui::lerp(30.0..=40.0, t);
        let offset = egui::lerp(50.0..=72.0, t);
        // One capsule holds all three actions; it grows out of the idle dash.
        let capsule = egui::Rect::from_center_size(
            c,
            egui::vec2(
                egui::lerp(
                    egui::lerp(36.0..=88.0, t)..=offset * 2.0 + side_size + 8.0,
                    side_t,
                ),
                egui::lerp(5.0..=side_size + 8.0, t),
            ),
        );
        if can_interact && let Some(shape) = &mut self.input_shape {
            // Cover the painted capsule (the region adds 2 per side), the side
            // buttons once clickable, and never less than the idle dash target.
            let sides = if side_t > 0.65 {
                offset * 2.0 + side_size
            } else {
                0.0
            };
            shape.apply(
                egui::Rect::from_center_size(
                    c,
                    egui::vec2(
                        (capsule.width() - 4.0).max(sides).max(72.0),
                        (capsule.height() - 4.0).max(22.0),
                    ),
                ),
                ui.ctx().pixels_per_point(),
            );
        }
        let central_alpha = if can_interact {
            1.0
        } else if self.overlay_mode == OverlayMode::Recording {
            1.0 - wave_progress
        } else {
            0.0
        };
        if can_interact {
            let ready = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
            let wayland = std::env::var("XDG_SESSION_TYPE").ok().as_deref() == Some("wayland");
            let color = if ready || wayland {
                egui::Color32::from_rgba_unmultiplied(196, 201, 210, 210)
            } else {
                egui::Color32::from_rgb(235, 91, 91)
            };
            ui.painter().rect_filled(
                egui::Rect::from_center_size(c, egui::vec2(36.0, 5.0)),
                egui::CornerRadius::same(3),
                color.gamma_multiply(1.0 - t),
            );
        }
        let capsule_alpha = t * central_alpha;
        if capsule_alpha > 0.0 {
            let radius = (capsule.height() / 2.0).round() as u8;
            ui.painter().rect_filled(
                capsule,
                egui::CornerRadius::same(radius),
                PILL.gamma_multiply(capsule_alpha),
            );
            crate::overlay::MumblApp::paint_pill_border(
                ui.painter(),
                capsule,
                radius,
                capsule_alpha,
            );
        }
        let (transforms_on, transforms_label) = {
            let config = lock(&self.shared.config);
            let label = if !config.transforms.enabled {
                "Transforms off"
            } else if config.transforms.mode == mumbl_core::TransformMode::Polish {
                "Polish"
            } else {
                "Prompt Engineer"
            };
            (config.transforms.enabled, label)
        };
        let buttons = [
            (
                "Scratchpad",
                egui::Rect::from_center_size(
                    c + egui::vec2(-offset, 0.0),
                    egui::vec2(side_size, side_size),
                ),
            ),
            (
                "Hold to dictate",
                egui::Rect::from_center_size(
                    c,
                    egui::vec2(egui::lerp(36.0..=88.0, t), egui::lerp(5.0..=40.0, t)),
                ),
            ),
            (
                "Transforms",
                egui::Rect::from_center_size(
                    c + egui::vec2(offset, 0.0),
                    egui::vec2(side_size, side_size),
                ),
            ),
        ];
        let mut desired_label = None;
        for (index, (label, button)) in buttons.into_iter().enumerate() {
            let enabled = can_interact && (index == 1 || side_t > 0.65);
            // The central hit target never shrinks below the idle dash. Side
            // actions are only clickable once they have visibly appeared.
            let hit = if index == 1 {
                button.union(idle)
            } else {
                button
            };
            let response = ui.interact(
                hit,
                ui.id().with(label),
                if enabled {
                    egui::Sense::click()
                } else {
                    egui::Sense::hover()
                },
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label)
            });
            let active = enabled && response.hovered();
            let highlight = self.hover_buttons[index].tick(active);
            if self.hover_buttons[index].in_progress() {
                ui.ctx().request_repaint();
            }
            let alpha = if index == 1 {
                t * central_alpha
            } else {
                side_t
            };
            let fill = if index == 1 {
                palette::BRAND.lerp_to_gamma(palette::BRAND_TEXT, highlight * 0.35)
            } else {
                egui::Color32::WHITE.gamma_multiply(0.10 * highlight)
            };
            let radius = (button.height() / 2.0).round() as u8;
            let painter = ui.painter();
            painter.rect_filled(
                button,
                egui::CornerRadius::same(radius),
                fill.gamma_multiply(alpha),
            );
            // A disabled transform keeps its place but reads as switched off.
            let icon_alpha = if index == 2 && !transforms_on {
                alpha * 0.4
            } else {
                alpha
            };
            paint_icon(painter, button.center(), index, icon_alpha);
            if active {
                desired_label = Some(index);
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                if ui.input(|input| input.pointer.button_pressed(egui::PointerButton::Secondary)) {
                    self.open_settings(ui.ctx());
                }
            }
            match index {
                0 if enabled && response.clicked() => {
                    self.scratchpad_open = true;
                    self.scratchpad_focus = true;
                    ui.ctx().request_repaint();
                }
                1 if active => self.handle_mic_press(ui),
                2 if enabled && response.clicked() => {
                    if self.transform_menu_open {
                        self.close_transform_menu(ui.ctx(), false);
                    } else {
                        self.open_transform_menu(ui.ctx());
                    }
                }
                _ => {}
            }
        }
        // Fade the old label out before introducing a different one; switching
        // buttons never snaps a fully opaque bubble across the toolbar.
        if self.hover_label != desired_label && self.hover_label_motion.value < 0.01 {
            self.hover_label = desired_label;
        }
        let label_t = self
            .hover_label_motion
            .tick(self.hover_label.is_some() && self.hover_label == desired_label);
        if self.hover_label_motion.in_progress() {
            ui.ctx().request_repaint();
        }
        if let Some(index) = self.hover_label {
            let alpha = label_t * t;
            // The transforms bubble names the mode; the button itself stays "Transforms".
            let label = if index == 2 {
                transforms_label
            } else {
                buttons[index].0
            };
            let painter = ui.painter();
            let color = egui::Color32::WHITE.gamma_multiply(alpha);
            let text =
                painter.layout_no_wrap(label.to_owned(), egui::FontId::proportional(13.0), color);
            let size = text.size() + egui::vec2(22.0, 12.0);
            let x = bubble_center_x(buttons[index].1.center().x, size.x, ui.max_rect().x_range());
            let bubble = egui::Rect::from_center_size(
                egui::pos2(x, toolbar.top() - 22.0 + 3.0 * (1.0 - label_t)),
                size,
            );
            let radius = (bubble.height() / 2.0).round() as u8;
            painter.rect_filled(
                bubble,
                egui::CornerRadius::same(radius),
                PILL.gamma_multiply(alpha),
            );
            crate::overlay::MumblApp::paint_pill_border(painter, bubble, radius, alpha);
            painter.galley(bubble.center() - text.size() / 2.0, text, color);
        }
        can_interact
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
        let close = crate::overlay::show_window(
            self.shared.clone(),
            ctx,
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
                        ui.label(format!(
                            "Write here or dictate with {}. Kept until you quit Mumbl.",
                            lock(&self.shared.config).dictation_hotkey.label()
                        ));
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
                                        self.shared.copy_manually(&self.scratchpad_text)
                                    {
                                        self.shared.set_error(format!("{error:#}"));
                                    }
                                    self.scratchpad_focus = true;
                                }
                                let latest = lock(&self.shared.history)
                                    .last()
                                    .map(|entry| entry.text.trim().to_owned());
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
                                    self.scratchpad_undo = None;
                                    self.scratchpad_focus = true;
                                }
                            });
                        });
                        ui.horizontal_wrapped(|ui| {
                            let transforms = lock(&self.shared.config).transforms.clone();
                            if ui
                                .add_enabled(
                                    transforms.enabled
                                        && !busy
                                        && !self.scratchpad_text.trim().is_empty(),
                                    egui::Button::new(transforms.mode.label()),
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
                                self.open_transform_menu(ctx);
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
                            if editor.changed() {
                                self.scratchpad_undo = None;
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

/// Centre of a hover label: over its button, kept inside the window. A label
/// wider than the window is centred instead of panicking in `f32::clamp`.
fn bubble_center_x(anchor: f32, width: f32, bounds: egui::Rangef) -> f32 {
    let (min, max) = (
        bounds.min + width / 2.0 + 2.0,
        bounds.max - width / 2.0 - 2.0,
    );
    if min <= max {
        anchor.clamp(min, max)
    } else {
        bounds.center()
    }
}

fn paint_icon(painter: &egui::Painter, center: egui::Pos2, icon: usize, alpha: f32) {
    let color = egui::Color32::WHITE.gamma_multiply(alpha);
    let stroke = egui::Stroke::new(1.8, color);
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
                color,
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
            // Sparkles: a large four-point star and a small one above right.
            // A concave star cannot be one convex_polygon, so each is a
            // triangle fan from its centre: no overlap, even under fades.
            // shortcut: a raw mesh is not feathered; add an alpha-0 edge ring if
            // the star looks jagged at 1x scale.
            let mut mesh = egui::Mesh::default();
            for (c, r) in [(p(-2.0, 2.0), 8.0), (p(6.0, -6.0), 4.0)] {
                let w = r * 0.28;
                let base = mesh.vertices.len() as u32;
                mesh.colored_vertex(c, color);
                for v in [
                    egui::vec2(0.0, -r),
                    egui::vec2(w, -w),
                    egui::vec2(r, 0.0),
                    egui::vec2(w, w),
                    egui::vec2(0.0, r),
                    egui::vec2(-w, w),
                    egui::vec2(-r, 0.0),
                    egui::vec2(-w, -w),
                ] {
                    mesh.colored_vertex(c + v, color);
                }
                for i in 0..8 {
                    mesh.add_triangle(base, base + 1 + i, base + 1 + (i + 1) % 8);
                }
            }
            painter.add(mesh);
        }
    }
}

#[cfg(test)]
mod animation_tests {
    use super::*;

    #[test]
    fn hover_label_stays_inside_the_window_and_centres_when_too_wide() {
        let window = egui::Rangef::new(0.0, 196.0);
        assert_eq!(bubble_center_x(190.0, 80.0, window), 154.0);
        assert_eq!(bubble_center_x(98.0, 80.0, window), 98.0);
        // Wider than the window: used to panic with min > max.
        assert_eq!(bubble_center_x(170.0, 230.0, window), 98.0);
    }

    #[test]
    fn long_idle_frame_never_skips_the_reveal() {
        let mut motion = HoverMotion::new();
        motion.advance(true, 60.0);
        assert_eq!(motion.value, 0.0);
        assert!(motion.in_progress());
        let mut capped = HoverMotion::new();
        capped.advance(true, 0.0);
        capped.advance(true, 0.05);
        motion.advance(true, 60.0);
        assert_eq!(motion.value, capped.value);
        assert!(motion.value < 0.5);
    }

    #[test]
    fn reversing_retains_position_and_velocity_and_eventually_settles() {
        let mut motion = HoverMotion::new();
        motion.advance(true, 0.0);
        for _ in 0..8 {
            motion.advance(true, 1.0 / 60.0);
        }
        let position = motion.value;
        let velocity = motion.velocity;
        motion.advance(false, 1.0 / 60.0);
        assert_eq!(motion.value, position);
        assert_eq!(motion.velocity, velocity);
        motion.advance(false, 1.0 / 60.0);
        assert!((motion.value - position).abs() < 0.04);
        for _ in 0..120 {
            motion.advance(false, 1.0 / 60.0);
            assert!((0.0..=1.0).contains(&motion.value));
        }
        assert_eq!(motion.value, 0.0);
        assert!(!motion.in_progress());
    }

    #[test]
    fn reveal_is_monotonic_and_independent_of_frame_rate() {
        let sample = |fps: u32| {
            let mut motion = HoverMotion::new();
            motion.advance(true, 0.0);
            let mut last = 0.0;
            for _ in 0..fps / 5 {
                motion.advance(true, 1.0 / fps as f32);
                assert!(motion.value >= last && motion.value <= 1.0);
                last = motion.value;
            }
            motion.value
        };
        assert!((sample(60) - sample(120)).abs() < 0.00001);
        assert!(sample(60) > 0.9);
    }
}
