mod control;
mod input;
mod overlay;
mod session;
mod settings;

use crate::control::start_control_server;
use crate::input::{InputShape, start_push_to_talk};
use crate::overlay::{LevelMeter, MumblApp, OVERLAY_WINDOW_SIZE, OverlayMode, WaveAnimation};
use crate::session::Shared;
use crate::settings::{SettingsCache, SettingsPage};
use anyhow::Result;
use eframe::egui;
use std::{fs, sync::Arc, thread};

fn main() -> Result<()> {
    let shared = Arc::new(Shared::new());
    start_control_server(shared.clone())?;
    let monitor = mumbl_platform::active_monitor();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(OVERLAY_WINDOW_SIZE)
            .with_min_inner_size(OVERLAY_WINDOW_SIZE)
            .with_max_inner_size(OVERLAY_WINDOW_SIZE)
            .with_resizable(false)
            .with_decorations(false)
            .with_transparent(true)
            .with_has_shadow(true)
            .with_taskbar(false)
            .with_active(false)
            .with_window_type(egui::X11WindowType::Dock)
            .with_always_on_top(),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Mumbl",
        options,
        Box::new(move |cc| {
            shared.set_context(cc.egui_ctx.clone());
            start_push_to_talk(shared.clone());
            shared.prewarm_worker();
            if let Some(monitor) = monitor {
                thread::spawn(move || mumbl_platform::position_overlay(monitor));
            }
            Ok(Box::new(MumblApp {
                input_shape: InputShape::new(cc),
                monitor,
                resize_requested_at: None,
                shared,
                replacement_from: String::new(),
                replacement_to: String::new(),
                settings_open: false,
                mouse_recording: false,
                overlay_mode: OverlayMode::Idle,
                error_shown_at: None,
                wave: WaveAnimation::new(),
                meter: LevelMeter::new(),
                settings_page: SettingsPage::Overview,
                settings_cache: SettingsCache::default(),
            }))
        }),
    );
    let _ = fs::remove_file(mumbl_platform::socket_path());
    result.map_err(|error| anyhow::anyhow!(error.to_string()))
}
