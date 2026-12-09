//! The Settings window: sidebar navigation, theme, and one module per page.

mod audio;
mod diagnostics;
mod model;
mod overview;
mod text;
mod widgets;

pub(crate) use widgets::*;

use crate::overlay::MumblApp;
use crate::session::{lock, save_config};
use eframe::egui;
use mumbl_core::{SessionPhase, UserConfig};
use std::{
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsPage {
    Overview,
    Audio,
    Model,
    Text,
    Transforms,
    Diagnostics,
}

impl SettingsPage {
    pub(crate) const ALL: [Self; 6] = [
        Self::Overview,
        Self::Audio,
        Self::Model,
        Self::Text,
        Self::Transforms,
        Self::Diagnostics,
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Audio => "Audio",
            Self::Model => "Model",
            Self::Text => "Text",
            Self::Transforms => "Transforms",
            Self::Diagnostics => "Diagnostics",
        }
    }

    pub(crate) fn subtitle(self) -> &'static str {
        match self {
            Self::Overview => "Dictation status and your past transcripts.",
            Self::Audio => "Which microphone Mumbl listens to and how it segments speech.",
            Self::Model => "The local Whisper model used for recognition.",
            Self::Text => "How the transcript is delivered and cleaned up.",
            Self::Transforms => "Polish writing or turn it into a prompt with local Ollama.",
            Self::Diagnostics => "What this desktop session supports.",
        }
    }
}

/// System queries shown in Settings are refreshed on a timer rather than every
/// frame; each one spawns a process.
#[derive(Default)]
pub(crate) struct SettingsCache {
    pub(crate) sources: Vec<mumbl_platform::AudioSource>,
    pub(crate) default_source: Option<String>,
    pub(crate) report: Option<mumbl_platform::CapabilityReport>,
    pub(crate) refreshed: Option<Instant>,
}

impl SettingsCache {
    pub(crate) const TTL: Duration = Duration::from_secs(4);

    pub(crate) fn refresh_if_stale(&mut self) {
        if self.refreshed.is_none_or(|at| at.elapsed() > Self::TTL) {
            self.refresh();
        }
    }

    pub(crate) fn refresh(&mut self) {
        let report = mumbl_platform::doctor();
        self.sources = report
            .audio_sources
            .iter()
            .filter(|source| !source.monitor)
            .cloned()
            .collect();
        self.default_source = mumbl_platform::default_audio_source_name();
        self.report = Some(report);
        self.refreshed = Some(Instant::now());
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
    /// Draws the whole Settings window. Returns true when it should close.
    pub(crate) fn settings_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        phase: SessionPhase,
    ) -> bool {
        apply_settings_style(ui.style_mut());
        ui.painter().rect_filled(ui.max_rect(), 0.0, theme::WINDOW);
        self.settings_cache.refresh_if_stale();

        egui::Panel::left("mumbl-settings-nav")
            .exact_size(196.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::SIDEBAR)
                    .inner_margin(egui::Margin::symmetric(14, 18)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    let icon = app_icon_texture(ui.ctx());
                    ui.add(egui::Image::new(&icon).fit_to_exact_size(egui::vec2(32.0, 32.0)));
                    ui.add_space(2.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 1.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("Mumbl")
                                    .size(16.0)
                                    .family(crate::fonts::semibold()),
                            );
                            ui.label(muted(format!("v{}", env!("CARGO_PKG_VERSION"))).size(11.0));
                        });
                        ui.label(muted("Offline dictation").size(11.5));
                    });
                });
                ui.add_space(22.0);
                for page in SettingsPage::ALL {
                    let selected = self.settings_page == page;
                    let text = egui::RichText::new(page.title())
                        .size(14.5)
                        .color(if selected { theme::TEXT } else { theme::MUTED });
                    let button = egui::Button::new(if selected {
                        text.family(crate::fonts::semibold())
                    } else {
                        text
                    })
                    .fill(if selected {
                        theme::ACCENT.gamma_multiply(0.14)
                    } else {
                        egui::Color32::TRANSPARENT
                    })
                    .stroke(egui::Stroke::NONE)
                    .corner_radius(egui::CornerRadius::same(8))
                    .min_size(egui::vec2(ui.available_width(), 34.0));
                    let response = ui.add(button);
                    if selected {
                        let bar = egui::Rect::from_min_size(
                            response.rect.left_top() + egui::vec2(0.0, 9.0),
                            egui::vec2(3.0, response.rect.height() - 18.0),
                        );
                        ui.painter()
                            .rect_filled(bar, egui::CornerRadius::same(2), theme::ACCENT);
                    }
                    if response.clicked() {
                        self.settings_page = page;
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.add_space(2.0);
                    // Quit is deliberately quiet: it is always on screen, so it
                    // must not shout. The title bar already closes the window.
                    let quit = ui.add(
                        egui::Button::new(muted("Quit Mumbl").size(13.5))
                            .fill(egui::Color32::TRANSPARENT)
                            .stroke(egui::Stroke::NONE)
                            .min_size(egui::vec2(0.0, 30.0)),
                    );
                    if quit.clicked() {
                        ctx.send_viewport_cmd_to(
                            egui::ViewportId::ROOT,
                            egui::ViewportCommand::Close,
                        );
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(
                // No panel margin: the scroll bar belongs at the window edge,
                // so the page padding lives inside the scrolled content.
                egui::Frame::new().fill(theme::WINDOW),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(egui::Margin {
                                left: 28,
                                right: 28,
                                top: 24,
                                bottom: 12,
                            })
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let page = self.settings_page;
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(page.title())
                                            .size(24.0)
                                            .family(crate::fonts::semibold()),
                                    );
                                    if page == SettingsPage::Overview {
                                        self.status_badge(ui, phase);
                                    }
                                });
                                ui.label(muted(page.subtitle()));
                                ui.add_space(16.0);
                                match page {
                                    SettingsPage::Overview => self.settings_overview(ui, phase),
                                    SettingsPage::Audio => self.settings_audio(ui),
                                    SettingsPage::Model => self.settings_model(ui),
                                    SettingsPage::Text => self.settings_text(ui),
                                    SettingsPage::Transforms => self.settings_transforms(ui),
                                    SettingsPage::Diagnostics => self.settings_diagnostics(ui),
                                }
                                ui.add_space(12.0);
                            });
                    });
            });
        false
    }

    pub(crate) fn save_config_or_report(&self, config: &UserConfig) {
        if let Err(error) = save_config(config) {
            self.shared.set_error(format!("save settings: {error:#}"));
        }
    }

    pub(crate) fn request_model(&self, profile: &mumbl_asr::ModelProfile) {
        let shared = self.shared.clone();
        let selected = profile.name.to_owned();
        if !shared.model_installing.swap(true, Ordering::SeqCst) {
            shared.set_status(format!("Checking or repairing {selected}…"));
            thread::spawn(move || {
                match mumbl_asr::install_model(&selected)
                    .and_then(|_| shared.activate_model(&selected))
                {
                    Ok(()) => shared.set_status(format!("{selected} is installed and active.")),
                    Err(error) => {
                        shared.set_error(format!("{error:#}"));
                        shared.set_status("Model check or repair failed.");
                    }
                }
                shared.model_installing.store(false, Ordering::SeqCst);
                shared.repaint();
            });
        }
    }
}
