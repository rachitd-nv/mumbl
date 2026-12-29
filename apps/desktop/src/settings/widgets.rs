//! Reusable pieces of the Settings look: cards, rows, chips, buttons, toggles.

use super::{
    icons::{self, Icon},
    theme,
};
use eframe::{egui, emath};

pub(crate) fn section(ui: &mut egui::Ui, title: &str) {
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: 16,
            ..Default::default()
        })
        .show(ui, |ui| {
            ui.label(muted(title).size(14.).family(crate::fonts::semibold()));
        });
    ui.add_space(8.);
}

pub(crate) fn group<R>(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(egui::Stroke::new(1., theme::CARD_STROKE))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(15, 0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.;
            contents(ui)
        })
        .inner
}

pub(crate) fn rule(ui: &mut egui::Ui) {
    let r = ui.available_rect_before_wrap();
    ui.painter().hline(
        (r.left() - 15.)..=(r.right() + 15.),
        r.top(),
        egui::Stroke::new(1., theme::CARD_STROKE),
    );
    ui.add_space(1.);
}

pub(crate) fn card<R>(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(egui::Stroke::new(1.0, theme::CARD_STROKE))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(15, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.;
            add_contents(ui)
        })
        .inner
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

/// Fixed-size controls align on the right. Wider editors move below the
/// label when both columns would no longer fit, before any input is handled.
fn columns(width: f32, control: f32) -> Option<f32> {
    let label = width - control - 16.0;
    (label >= 160.0).then_some(label)
}

pub(crate) fn switch_row(
    ui: &mut egui::Ui,
    title: &str,
    description: &str,
    value: &mut bool,
) -> bool {
    setting_row(ui, title, description, |ui| {
        switch(ui, title, value).changed()
    })
}

pub(crate) fn setting_row<R>(
    ui: &mut egui::Ui,
    title: &str,
    description: &str,
    control: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    control_row(ui, title, description, 42., control)
}

pub(crate) fn control_row<R>(
    ui: &mut egui::Ui,
    title: &str,
    description: &str,
    control_width: f32,
    control: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    row(ui, None, title, description, control_width, control)
}

pub(super) fn row<R>(
    ui: &mut egui::Ui,
    icon: Option<Icon>,
    title: &str,
    description: &str,
    control_width: f32,
    control: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let description = (description, theme::MUTED, 0.);
    row_with(ui, icon, title, description, control_width, control)
}

/// A [`row`] whose description has a colour and keeps at least a height, so
/// it can change without moving what is below.
pub(super) fn row_with<R>(
    ui: &mut egui::Ui,
    icon: Option<Icon>,
    title: &str,
    (description, color, room): (&str, egui::Color32, f32),
    control_width: f32,
    control: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let mut rect = ui.available_rect_before_wrap();
    let start = rect.min;
    if icon.is_some() {
        rect.min.x += 26.;
    }
    let width = rect.width();
    let split = columns(width, control_width).or_else(|| {
        // A short, single-line label (for example Mode) only needs its measured
        // width. Descriptions always retain the full reading column.
        if !description.is_empty() {
            return None;
        }
        let available = width - control_width - 16.;
        let label =
            ui.painter()
                .layout_no_wrap(title.into(), egui::FontId::proportional(14.), theme::TEXT);
        (label.size().x <= available).then_some(available)
    });
    let text_width = split.unwrap_or(width);
    let title_galley = ui.painter().layout(
        title.into(),
        egui::FontId::proportional(14.),
        theme::TEXT,
        text_width,
    );
    let detail = (!description.is_empty()).then(|| {
        ui.painter().layout(
            description.into(),
            egui::FontId::proportional(12.),
            color,
            text_width,
        )
    });
    let copy_height =
        title_galley.size().y + detail.as_ref().map_or(0., |d| d.size().y.max(room) + 4.);
    let height = (copy_height + 18.).max(if detail.is_some() { 60. } else { 44. });
    let label_pos = rect.left_top() + egui::vec2(0., (height - copy_height) / 2.);
    if let Some(icon) = icon {
        icons::draw(
            ui.painter(),
            egui::pos2(start.x + 8., label_pos.y + title_galley.size().y / 2.),
            icon,
            theme::MUTED,
        );
    }
    let mut label = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
        label_pos,
        egui::vec2(text_width, copy_height),
    )));
    label.spacing_mut().item_spacing.y = 4.;
    label.add(egui::Label::new(title_galley));
    if let Some(detail) = detail {
        label.add(egui::Label::new(detail));
    }
    let control_rect = match split {
        Some(left) => egui::Rect::from_min_size(
            rect.left_top() + egui::vec2(left + 16., 0.),
            egui::vec2(control_width, height),
        ),
        None => egui::Rect::from_min_size(
            rect.left_top() + egui::vec2(0., height - 2.),
            egui::vec2(width, 34.),
        ),
    };
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(title)
            .max_rect(control_rect)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    child.spacing_mut().item_spacing.y = 6.;
    let result = control(&mut child);
    let bottom = child.min_rect().bottom().max(control_rect.bottom())
        + if split.is_some() { 0. } else { 10. };
    ui.advance_cursor_after_rect(egui::Rect::from_min_max(
        start,
        egui::pos2(rect.right(), bottom),
    ));
    result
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
            .id(egui::Id::new(("settings-field", hint)))
            .hint_text(hint)
            .desired_width(width.max(60.0))
            .margin(egui::Margin::symmetric(10, 8)),
    )
}

/// A text-only secondary action such as Remove; quiet until hovered.
pub(crate) fn subtle_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    button(ui, text, ButtonKind::Subtle, ui.is_enabled(), false)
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

#[derive(Clone, Copy, PartialEq)]
pub(super) enum KeyLook {
    Rest,
    /// Held down right now.
    Pressed,
    /// Can't be used; a sentence nearby says why.
    Problem,
}

/// A shortcut as key caps, `Ctrl` + `Super`. `size` is the text size.
pub(super) struct KeyCaps {
    caps: Vec<std::sync::Arc<egui::Galley>>,
    plus: std::sync::Arc<egui::Galley>,
    names: String,
    size: f32,
}

impl KeyCaps {
    pub(super) fn new(ui: &egui::Ui, names: &[&str], size: f32) -> Self {
        let text = |text: &str| {
            let font = egui::FontId::monospace(size);
            ui.painter()
                .layout_no_wrap(text.into(), font, egui::Color32::PLACEHOLDER)
        };
        Self {
            caps: names.iter().map(|name| text(name)).collect(),
            plus: text("+"),
            names: names.join(" + "),
            size,
        }
    }

    fn padding(&self) -> egui::Vec2 {
        self.size * egui::vec2(0.56, 0.24)
    }

    /// Smaller text when `names` would be wider than `width`.
    pub(super) fn fit(ui: &egui::Ui, names: &[&str], size: f32, width: f32) -> Self {
        let caps = Self::new(ui, names, size);
        if caps.width() <= width {
            return caps;
        }
        Self::new(ui, names, size * width / caps.width())
    }

    pub(super) fn width(&self) -> f32 {
        let caps: f32 = self.caps.iter().map(|cap| cap.size().x).sum();
        let gaps = self.caps.len().saturating_sub(1) as f32;
        caps + self.caps.len() as f32 * 2. * self.padding().x
            + gaps * (self.plus.size().x + self.size)
    }

    pub(super) fn show(self, ui: &mut egui::Ui, look: KeyLook) {
        let padding = self.padding();
        let height = self.plus.size().y + padding.y * 2.;
        let size = egui::vec2(self.width(), height + 2.);
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
        let (fill, stroke, text) = match look {
            KeyLook::Rest => (theme::FIELD, theme::CARD_STROKE, theme::TEXT),
            KeyLook::Pressed => (theme::ACCENT, theme::ACCENT_TEXT, theme::ACCENT_INK),
            KeyLook::Problem => (theme::FIELD, theme::WARN, theme::TEXT),
        };
        // A key goes down as far as its edge is high.
        let sink = if look == KeyLook::Pressed { 2. } else { 0. };
        let mut x = rect.left();
        for (i, cap) in self.caps.into_iter().enumerate() {
            if i > 0 {
                let at = egui::pos2(x + self.size / 2., rect.top() + padding.y);
                x += self.plus.size().x + self.size;
                ui.painter().galley(at, self.plus.clone(), theme::MUTED);
            }
            let size = egui::vec2(cap.size().x + padding.x * 2., height);
            let key = egui::Rect::from_min_size(egui::pos2(x, rect.top() + sink), size);
            let edge = key.translate(egui::vec2(0., 2. - sink));
            ui.painter().rect_filled(edge, 6., stroke);
            ui.painter().rect(
                key,
                6.,
                fill,
                egui::Stroke::new(1., stroke),
                egui::StrokeKind::Inside,
            );
            ui.painter().galley(key.min + padding, cap, text);
            x += size.x;
        }
        let names = self.names;
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &names)
        });
    }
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
        .inner_margin(egui::Margin::same(2))
        .outer_margin(egui::Margin::symmetric(0, 4))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.spacing_mut().interact_size.y = 28.;
            ui.spacing_mut().button_padding.y = 4.;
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
    switch(ui, "Toggle", on).changed()
}

pub(crate) fn switch(ui: &mut egui::Ui, label: &str, on: &mut bool) -> egui::Response {
    let size = egui::vec2(42.0, 24.0);
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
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
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *on, label)
    });
    focus_ring(ui, &response, 12);
    response
}

pub(super) const ICON_BUTTON_SIZE: f32 = 32.;

pub(super) fn icon_button(ui: &mut egui::Ui, icon: Icon, label: &str) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::Vec2::splat(ICON_BUTTON_SIZE), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let pressed = response.is_pointer_button_down_on();
    let active = response.hovered() || response.has_focus() || pressed;
    if active {
        let fill = if pressed {
            theme::ACCENT.gamma_multiply(0.35)
        } else {
            theme::FIELD_HOVER
        };
        ui.painter().rect_filled(rect.shrink(2.), 6, fill);
    }
    let confirmed = matches!(icon, Icon::Copied);
    let color = if confirmed {
        theme::ACCENT_TEXT
    } else if active {
        theme::TEXT
    } else {
        theme::MUTED
    };
    icons::draw(ui.painter(), rect.center(), icon, color);
    focus_ring(ui, &response, 6);
    let tooltip = if confirmed { "Copied" } else { label };
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(egui::RichText::new(tooltip).size(12.).color(theme::TEXT))
}

pub(crate) fn value_button(
    ui: &mut egui::Ui,
    label: &str,
    text: &str,
    icon: Icon,
) -> egui::Response {
    // The keyboard is wider than the arrows.
    let wide = if matches!(icon, Icon::Keyboard) {
        5.
    } else {
        0.
    };
    let font = egui::FontId::new(13., crate::fonts::semibold());
    let galley = ui.painter().layout(
        text.into(),
        font,
        theme::TEXT,
        (ui.available_width() - 24. - wide).max(20.),
    );
    let size = egui::vec2(
        galley.size().x + 24. + wide,
        32f32.max(galley.size().y + 8.),
    );
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let response = ui.interact(
        rect,
        ui.make_persistent_id(("value", label)),
        egui::Sense::click(),
    );
    if response.hovered() {
        ui.painter().rect_filled(rect, 5., theme::FIELD_HOVER);
    }
    ui.painter().galley(
        rect.left_center() + egui::vec2(4., -galley.size().y * 0.5),
        galley,
        theme::TEXT,
    );
    icons::draw(
        ui.painter(),
        rect.right_center() - egui::vec2(7. + wide, 0.),
        icon,
        theme::MUTED,
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            format!("{label}, {text}"),
        )
    });
    focus_ring(ui, &response, 5);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[derive(Clone, Copy, PartialEq)]
enum ButtonKind {
    /// Accent-filled; the page's main action.
    Primary,
    /// A filled secondary action.
    Quiet,
    /// Text only until hovered, such as Remove.
    Subtle,
}

/// Every Settings button: eases its colours on hover over 0.15 s and presses
/// in to 97% while held. egui lays the button out and draws its text, so
/// sizes match its own buttons; the frame is painted underneath. `enter`
/// adds a return key, for buttons Enter also triggers.
fn button(
    ui: &mut egui::Ui,
    text: &str,
    kind: ButtonKind,
    enabled: bool,
    enter: bool,
) -> egui::Response {
    const KEY: f32 = 18.0;
    let enabled = enabled && ui.is_enabled();
    let visuals = ui.visuals().widgets.clone();
    let ctx = ui.ctx().clone();
    // The hover and press from last frame drive this frame's colours.
    let id = ui.next_auto_id();
    let last = ctx.read_response(id);
    let hovered = enabled && last.as_ref().is_some_and(|r| r.hovered());
    let held = enabled && last.as_ref().is_some_and(|r| r.is_pointer_button_down_on());
    let hover = ctx.animate_bool_with_time(id.with("hover"), hovered, 0.15);
    let press = ctx.animate_bool_with_time(id.with("press"), held, 0.1);
    let (height, radius, color) = match kind {
        ButtonKind::Primary => (34.0, 8.0, theme::ACCENT_INK),
        ButtonKind::Quiet => (34.0, 8.0, visuals.inactive.fg_stroke.color),
        ButtonKind::Subtle => (30.0, 6.0, theme::MUTED.lerp_to_gamma(theme::TEXT, hover)),
    };
    let mut label = egui::RichText::new(text).color(color);
    match kind {
        ButtonKind::Primary => label = label.family(crate::fonts::semibold()),
        ButtonKind::Subtle => label = label.size(13.5),
        ButtonKind::Quiet => {}
    }
    let key = id.with("enter");
    let atoms: egui::Atoms = if enter {
        egui::IntoAtoms::into_atoms((label, egui::Atom::custom(key, egui::vec2(KEY, KEY))))
    } else {
        egui::IntoAtoms::into_atoms(label)
    };
    let frame = ui.painter().add(egui::Shape::Noop);
    // egui's padding allows for the frame's stroke width; quiet buttons keep
    // theirs, invisibly, so they stay as wide as before.
    let width = match kind {
        ButtonKind::Quiet => visuals.inactive.bg_stroke.width,
        _ => 0.0,
    };
    let button = egui::Button::new(atoms)
        .fill(egui::Color32::TRANSPARENT)
        .stroke(egui::Stroke::new(width, egui::Color32::TRANSPARENT))
        .min_size(egui::vec2(0.0, height));
    // `atom_ui` reports where the return key goes; enter buttons are never
    // disabled, and `add_enabled` keeps `id` for enabled buttons.
    let (response, cap) = if enter {
        let laid_out = button.atom_ui(ui);
        let cap = laid_out.rect(key);
        (laid_out.response, cap)
    } else {
        (ui.add_enabled(enabled, button), None)
    };
    let rect = egui::Rect::from_center_size(
        response.rect.center(),
        response.rect.size() * (1.0 - 0.03 * press),
    );
    let (fill, stroke) = match kind {
        ButtonKind::Primary if !enabled => (theme::ACCENT.gamma_multiply(0.35), egui::Stroke::NONE),
        ButtonKind::Primary => (
            theme::ACCENT.lerp_to_gamma(theme::ACCENT_TEXT, 0.14 * hover),
            egui::Stroke::NONE,
        ),
        ButtonKind::Quiet => (
            visuals
                .inactive
                .weak_bg_fill
                .lerp_to_gamma(visuals.hovered.weak_bg_fill, hover),
            egui::Stroke::new(
                1.0,
                visuals
                    .inactive
                    .bg_stroke
                    .color
                    .lerp_to_gamma(visuals.hovered.bg_stroke.color, hover),
            ),
        ),
        ButtonKind::Subtle => (
            visuals.hovered.weak_bg_fill.gamma_multiply(hover),
            egui::Stroke::NONE,
        ),
    };
    let mut shape =
        egui::epaint::RectShape::new(rect, radius, fill, stroke, egui::StrokeKind::Inside);
    if !enabled && ui.is_enabled() {
        // Fade like the disabled text egui draws over it.
        let alpha = ui.visuals().disabled_alpha();
        shape.fill = shape.fill.gamma_multiply(alpha);
        shape.stroke.color = shape.stroke.color.gamma_multiply(alpha);
    }
    ui.painter().set(frame, shape);
    if let Some(cap) = cap {
        // A small return key: a rounded cap with a painted ↵.
        let painter = ui.painter();
        painter.rect_filled(cap, 5.0, egui::Color32::WHITE.gamma_multiply(0.16));
        let line = egui::Stroke::new(1.3, color.gamma_multiply(0.9));
        let c = cap.center();
        let top = c + egui::vec2(3.5, -3.5);
        let corner = c + egui::vec2(3.5, 2.0);
        let tip = c + egui::vec2(-3.5, 2.0);
        painter.line_segment([top, corner], line);
        painter.line_segment([corner, tip], line);
        painter.line_segment([tip, tip + egui::vec2(2.4, -2.4)], line);
        painter.line_segment([tip, tip + egui::vec2(2.4, 2.4)], line);
    }
    focus_ring(ui, &response, radius as u8);
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

pub(crate) fn primary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    button(ui, text, ButtonKind::Primary, enabled, false)
}

/// A primary button that Enter also triggers; it shows a return key.
pub(crate) fn enter_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    button(ui, text, ButtonKind::Primary, true, true)
}

pub(crate) fn quiet_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    button(ui, text, ButtonKind::Quiet, true, false)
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

#[cfg(test)]
mod tests {
    #[test]
    fn columns_give_way_before_controls_overlap() {
        assert_eq!(super::columns(385., 210.), None);
        assert_eq!(super::columns(386., 210.), Some(160.));
        assert_eq!(super::columns(387., 210.), Some(161.));
    }
}
