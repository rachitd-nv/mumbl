//! Reusable pieces of the Settings look: cards, rows, chips, buttons, toggles.

use super::theme;
use eframe::{egui, emath};
use mumbl_core::SessionPhase;

pub(crate) fn card<R>(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(egui::Stroke::new(1.0, theme::CARD_STROKE))
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(egui::Margin::symmetric(20, 18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui)
        })
        .inner
}

pub(crate) fn card_title(ui: &mut egui::Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .size(15.5)
            .family(crate::fonts::semibold()),
    );
    ui.add_space(6.0);
}

pub(crate) fn muted(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text.into()).color(theme::MUTED)
}

pub(crate) fn hairline(ui: &mut egui::Ui) {
    ui.add_space(6.0);
    let rect = ui.available_rect_before_wrap();
    let y = rect.top();
    ui.painter().hline(
        rect.x_range(),
        y,
        egui::Stroke::new(1.0, theme::CARD_STROKE),
    );
    ui.add_space(8.0);
}

/// A settings row: title and description on the left, a control on the right.
pub(crate) fn setting_row<R>(
    ui: &mut egui::Ui,
    title: &str,
    description: &str,
    control_ui: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    // Text gets the width the control leaves, and short text is centred on a
    // taller control. Both sizes are measured each frame and reused on the
    // next, so there is no fixed reservation.
    let id = ui.id().with(("setting-row", title));
    let (control, text_height) = ui
        .data(|d| d.get_temp::<(egui::Vec2, f32)>(id))
        .unwrap_or((egui::vec2(48.0, 0.0), 0.0));
    // Consecutive rows read as one grouped list: a divider goes between rows
    // that directly follow each other, wherever their parent Ui is nested.
    let follows_row = egui::Id::new(("setting-row-end", ui.ctx().viewport_id()));
    let pass = ui.ctx().cumulative_pass_nr();
    if ui.data(|d| d.get_temp::<(u64, f32)>(follows_row)) == Some((pass, ui.cursor().top())) {
        hairline(ui);
    }
    let row = ui.horizontal(|ui| {
        let text_width = (ui.available_width() - control.x - 24.0).max(160.0);
        let text = ui.vertical(|ui| {
            ui.set_width(text_width);
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.add_space(((control.y - text_height) / 2.0).max(0.0));
            let top = ui.cursor().top();
            ui.label(egui::RichText::new(title).size(14.5));
            if !description.is_empty() {
                ui.add(egui::Label::new(muted(description).size(13.0)).wrap());
            }
            ui.min_rect().bottom() - top
        });
        let inner = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control_ui);
        let measured = (inner.response.rect.size(), text.inner);
        if (measured.0 - control).length() > 0.5 || (measured.1 - text_height).abs() > 0.5 {
            ui.data_mut(|d| d.insert_temp(id, measured));
            // Redo the pass with the new sizes before anything is shown; the
            // repaint covers a change measured in egui's last allowed pass.
            ui.ctx().request_discard("setting row measured");
            ui.ctx().request_repaint();
        }
        inner.inner
    });
    ui.data_mut(|d| d.insert_temp(follows_row, (pass, ui.cursor().top())));
    row.inner
}

/// A single-line field `width` wide, with the standard padding.
pub(crate) fn text_field(
    ui: &mut egui::Ui,
    text: &mut String,
    hint: &str,
    width: f32,
) -> egui::Response {
    ui.add(
        egui::TextEdit::singleline(text)
            .hint_text(hint)
            .desired_width(width.max(60.0))
            .margin(egui::Margin::symmetric(10, 8)),
    )
}

/// A text-only secondary action such as Remove; quiet until hovered.
pub(crate) fn subtle_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(muted(text).size(13.5))
            .fill(egui::Color32::TRANSPARENT)
            .stroke(egui::Stroke::NONE)
            .min_size(egui::vec2(0.0, 30.0)),
    )
}

/// A small tinted pill with fixed size; safe inside any layout.
pub(crate) fn chip(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(12.0), color);
    let padding = egui::vec2(9.0, 3.5);
    let (rect, _) = ui.allocate_exact_size(galley.size() + padding * 2.0, egui::Sense::hover());
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(255),
        color.gamma_multiply(0.16),
        egui::Stroke::new(1.0, color.gamma_multiply(0.55)),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.min + padding, galley, color);
}

/// A keyboard-key style badge.
pub(crate) fn key_cap(ui: &mut egui::Ui, text: &str) {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::monospace(12.5), theme::TEXT);
    let padding = egui::vec2(7.0, 3.0);
    let (rect, _) = ui.allocate_exact_size(galley.size() + padding * 2.0, egui::Sense::hover());
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(6),
        theme::FIELD,
        egui::Stroke::new(1.0, theme::CARD_STROKE),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.min + padding, galley, theme::TEXT);
}

/// A command badge whose text can be selected and copied.
pub(crate) fn command_cap(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new()
        .fill(theme::FIELD)
        .stroke(egui::Stroke::new(1.0, theme::CARD_STROKE))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(7, 3))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(text).monospace().size(12.5)).selectable(true),
            );
        });
}

/// Mutually exclusive options drawn as one pill, replacing a radio group.
pub(crate) fn segmented<T: PartialEq + Copy, const N: usize>(
    ui: &mut egui::Ui,
    value: &mut T,
    options: [(T, &str); N],
) {
    egui::Frame::new()
        .fill(theme::FIELD)
        .stroke(egui::Stroke::new(1.0, theme::CARD_STROKE))
        .corner_radius(egui::CornerRadius::same(9))
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let mut options = options.to_vec();
            // Keep reading order when placed in a right-to-left setting row.
            if ui.layout().prefer_right_to_left() {
                options.reverse();
            }
            for (option, label) in options {
                let selected = *value == option;
                let text = egui::RichText::new(label).size(13.5).color(if selected {
                    theme::ACCENT_INK
                } else {
                    theme::MUTED
                });
                let button = egui::Button::new(text)
                    .fill(if selected {
                        theme::ACCENT
                    } else {
                        egui::Color32::TRANSPARENT
                    })
                    .stroke(egui::Stroke::NONE)
                    .corner_radius(egui::CornerRadius::same(6))
                    .min_size(egui::vec2(0.0, 28.0));
                let response = ui.add(button);
                // Like the popup's mode_option: report radio state, show focus.
                let enabled = ui.is_enabled();
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::RadioButton,
                        enabled,
                        selected,
                        label,
                    )
                });
                focus_ring(ui, &response, 6);
                if response.clicked() {
                    *value = option;
                }
            }
        });
}

/// Keyboard focus for buttons whose fill and stroke are fixed, which hides
/// egui's own focus styling.
pub(crate) fn focus_ring(ui: &egui::Ui, response: &egui::Response, radius: u8) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            egui::CornerRadius::same(radius),
            egui::Stroke::new(1.5, theme::ACCENT_TEXT),
            egui::StrokeKind::Inside,
        );
    }
}

/// An animated on/off switch. Returns true when toggled this frame.
pub(crate) fn toggle(ui: &mut egui::Ui, on: &mut bool) -> bool {
    let size = egui::vec2(42.0, 24.0);
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    let mut changed = false;
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
        changed = true;
    }
    let t = ui.ctx().animate_bool(response.id, *on);
    let track = theme::FIELD_HOVER.lerp_to_gamma(theme::ACCENT, t);
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(255),
        track,
        egui::Stroke::new(1.0, theme::CARD_STROKE.gamma_multiply(1.0 - t)),
        egui::StrokeKind::Inside,
    );
    let radius = rect.height() / 2.0 - 3.0;
    let x = emath::lerp(
        (rect.left() + radius + 3.0)..=(rect.right() - radius - 3.0),
        t,
    );
    let knob = theme::TEXT.lerp_to_gamma(theme::ACCENT_INK, t);
    ui.painter()
        .circle_filled(egui::pos2(x, rect.center().y), radius, knob);
    changed
}

pub(crate) fn primary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    let fill = if enabled {
        theme::ACCENT
    } else {
        theme::ACCENT.gamma_multiply(0.35)
    };
    ui.add_enabled(
        enabled,
        egui::Button::new(
            egui::RichText::new(text)
                .color(theme::ACCENT_INK)
                .family(crate::fonts::semibold()),
        )
        .fill(fill)
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(8))
        .min_size(egui::vec2(0.0, 34.0)),
    )
}

pub(crate) fn quiet_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(text)
            .min_size(egui::vec2(0.0, 34.0))
            .corner_radius(egui::CornerRadius::same(8)),
    )
}

/// A painted check mark or exclamation mark; the default font has neither glyph.
pub(crate) fn status_mark(ui: &mut egui::Ui, ok: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 20.0), egui::Sense::hover());
    let c = rect.center();
    if ok {
        let stroke = egui::Stroke::new(2.0, theme::ACCENT);
        ui.painter().line_segment(
            [c + egui::vec2(-5.5, 0.5), c + egui::vec2(-1.5, 4.5)],
            stroke,
        );
        ui.painter().line_segment(
            [c + egui::vec2(-1.5, 4.5), c + egui::vec2(6.0, -4.5)],
            stroke,
        );
    } else {
        let stroke = egui::Stroke::new(2.0, theme::WARN);
        ui.painter().line_segment(
            [c + egui::vec2(0.0, -6.0), c + egui::vec2(0.0, 1.5)],
            stroke,
        );
        ui.painter()
            .circle_filled(c + egui::vec2(0.0, 5.5), 1.4, theme::WARN);
    }
}

pub(crate) fn phase_presentation(phase: SessionPhase) -> (&'static str, egui::Color32) {
    match phase {
        SessionPhase::Recording => ("Recording", theme::ACCENT_TEXT),
        SessionPhase::Finalizing | SessionPhase::Transcribing | SessionPhase::Transforming => {
            ("Processing", theme::INFO)
        }
        SessionPhase::Ready | SessionPhase::DeliveryAttempted => ("Ready", theme::ACCENT_TEXT),
        SessionPhase::Error => ("Failed", theme::DANGER),
        SessionPhase::Cancelled => ("Cancelled", theme::MUTED),
        SessionPhase::Idle => ("Idle", theme::MUTED),
    }
}
