//! The Settings window: sidebar navigation, theme, and one module per page.

mod audio;
mod diagnostics;
mod dictation;
mod dropped;
mod feedback;
mod history;
mod icons;
mod model;
mod onboarding;
mod output;
mod shell;
#[cfg(test)]
mod tests;
mod widgets;

pub(crate) use dictation::picker;
pub(crate) use feedback::SettingsCache;
pub(crate) use icons::Icon;
pub(crate) use widgets::*;

use crate::overlay::MumblApp;
use crate::session::{lock, phase_busy};
use eframe::egui;
use feedback::Availability;
use mumbl_core::{SessionPhase, UserConfig};
use std::{
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};

pub(crate) fn settings_viewport() -> egui::ViewportBuilder {
    egui::ViewportBuilder::default()
        .with_title("Mumbl Settings")
        .with_icon(crate::icon::app_icon())
        .with_app_id("io.mumbl.Mumbl")
        .with_maximized(true)
        // The window manager uses this size when the user restores the window.
        .with_inner_size([780.0, 640.0])
        .with_min_inner_size([620.0, 480.0])
        .with_decorations(true)
        .with_resizable(true)
        .with_transparent(false)
        .with_taskbar(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SettingsPage {
    Dictation,
    Audio,
    Output,
    Transforms,
    History,
    Diagnostics,
    AllModels,
    /// First-run setup; reached on first launch, from Diagnostics, or `mumblctl setup`.
    Setup,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Destination {
    Microphone,
    Timing,
    Model,
    MoreModels,
}

impl SettingsPage {
    pub(crate) const ALL: [Self; 6] = [
        Self::Dictation,
        Self::Audio,
        Self::Output,
        Self::Transforms,
        Self::History,
        Self::Diagnostics,
    ];
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Dictation => "Dictation",
            Self::Audio => "Audio",
            Self::Output => "Output",
            Self::Transforms => "Transforms",
            Self::History => "History",
            Self::Diagnostics => "Diagnostics",
            Self::AllModels => "All models",
            Self::Setup => "Get started",
        }
    }
}

pub(crate) mod theme {
    use eframe::egui::Color32;

    pub const WINDOW: Color32 = Color32::from_rgb(17, 18, 22);
    pub const SIDEBAR: Color32 = Color32::from_rgb(22, 23, 28);
    pub const CARD: Color32 = Color32::from_rgb(29, 31, 37);
    pub const CARD_STROKE: Color32 = Color32::from_rgb(44, 47, 56);
    pub const FIELD: Color32 = Color32::from_rgb(38, 41, 49);
    pub const FIELD_HOVER: Color32 = Color32::from_rgb(48, 52, 62);
    pub const TEXT: Color32 = Color32::from_rgb(230, 233, 238);
    pub const MUTED: Color32 = Color32::from_rgb(146, 152, 165);
    pub const ACCENT: Color32 = crate::palette::BRAND;
    pub const ACCENT_TEXT: Color32 = crate::palette::BRAND_TEXT;
    pub const ACCENT_INK: Color32 = crate::palette::ON_BRAND;
    pub const DANGER: Color32 = Color32::from_rgb(245, 83, 83);
    pub const INFO: Color32 = crate::palette::BRAND_TEXT;
    pub const WARN: Color32 = Color32::from_rgb(255, 176, 46);
}

/// The packaged app icon as a texture, uploaded once and kept in egui memory.
fn app_icon_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::new("mumbl-app-icon");
    if let Some(texture) = ctx.data(|data| data.get_temp(id)) {
        return texture;
    }
    // Loaded outside the memory lock: load_texture takes the context lock itself.
    let icon = crate::icon::app_icon();
    let texture = ctx.load_texture(
        "mumbl-app-icon",
        egui::ColorImage::from_rgba_unmultiplied(
            [icon.width as usize, icon.height as usize],
            &icon.rgba,
        ),
        egui::TextureOptions {
            mipmap_mode: Some(egui::TextureFilter::Linear),
            ..egui::TextureOptions::LINEAR
        },
    );
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
}

pub(crate) fn apply_settings_style(style: &mut egui::Style) {
    use egui::{FontFamily, FontId, TextStyle};
    let visuals = &mut style.visuals;
    visuals.dark_mode = true;
    visuals.panel_fill = theme::WINDOW;
    visuals.window_fill = theme::WINDOW;
    visuals.extreme_bg_color = theme::FIELD;
    visuals.faint_bg_color = theme::CARD;
    visuals.override_text_color = Some(theme::TEXT);
    visuals.selection.bg_fill = theme::ACCENT.gamma_multiply(0.35);
    visuals.selection.stroke = egui::Stroke::new(1.0, theme::ACCENT);
    visuals.hyperlink_color = theme::ACCENT_TEXT;
    let radius = egui::CornerRadius::same(8);
    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
        &mut visuals.widgets.noninteractive,
    ] {
        widget.corner_radius = radius;
        widget.bg_stroke = egui::Stroke::new(1.0, theme::CARD_STROKE);
        widget.fg_stroke.color = theme::TEXT;
        widget.expansion = 0.0;
    }
    visuals.widgets.noninteractive.bg_fill = theme::CARD;
    visuals.widgets.noninteractive.weak_bg_fill = theme::CARD;
    visuals.widgets.noninteractive.fg_stroke.color = theme::TEXT;
    visuals.widgets.inactive.bg_fill = theme::FIELD;
    visuals.widgets.inactive.weak_bg_fill = theme::FIELD;
    visuals.widgets.hovered.bg_fill = theme::FIELD_HOVER;
    visuals.widgets.hovered.weak_bg_fill = theme::FIELD_HOVER;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, theme::MUTED.gamma_multiply(0.6));
    visuals.widgets.active.bg_fill = theme::FIELD_HOVER;
    visuals.widgets.active.weak_bg_fill = theme::FIELD_HOVER;
    visuals.widgets.open.bg_fill = theme::FIELD_HOVER;
    visuals.widgets.open.weak_bg_fill = theme::FIELD_HOVER;

    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(14.0, 7.0);
    style.spacing.interact_size.y = 32.0;
    style.spacing.combo_width = 280.0;
    style.spacing.icon_width = 18.0;
    style.spacing.icon_width_inner = 10.0;
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(24.0, FontFamily::Proportional),
    );
    style
        .text_styles
        .insert(TextStyle::Body, FontId::new(14.0, FontFamily::Proportional));
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(14.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new(12.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(13.5, FontFamily::Monospace),
    );
}

impl MumblApp {
    pub(crate) fn edit_config(&self, edit: impl FnOnce(&mut UserConfig)) -> bool {
        if let Err(error) = self.shared.update_config(edit) {
            self.shared
                .set_error(format!("Could not save settings. {error:#}"));
            return false;
        }
        true
    }
}
