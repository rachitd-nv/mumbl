mod control;
mod cues;
mod diff;
mod fonts;
mod history;
mod hover;
mod icon;
mod input;
mod overlay;
mod palette;
mod playback;
mod session;
mod settings;
mod transforms;
mod tray;

use crate::control::start_control_server;
use crate::input::{InputShape, start_push_to_talk};
use crate::overlay::{LevelMeter, MumblApp, OVERLAY_WINDOW_SIZE, OverlayMode, WaveAnimation};
use crate::session::Shared;
use crate::settings::{SettingsCache, SettingsPage};
use anyhow::Result;
use eframe::egui;
use std::{
    fs,
    sync::{Arc, atomic::Ordering},
};

fn main() -> Result<()> {
    let socket = mumbl_platform::socket_path()?;
    let shared = Arc::new(Shared::new());
    {
        let config = session::lock(&shared.config);
        if !config.setup_done && !config.has_dictated {
            shared.show_setup_requested.store(true, Ordering::SeqCst);
            shared.show_settings_requested.store(true, Ordering::SeqCst);
        }
    }
    start_control_server(shared.clone(), &socket)?;
    tray::spawn(shared.clone());
    let monitor = mumbl_platform::active_monitor();
    // On Wayland the compositor decides where a top-level window goes and
    // ignores every dock/always-on-top/skip-taskbar hint, so the overlay ends
    // up as a plain window in the top-left corner. Whenever an X display is
    // reachable (XWayland on GNOME/KDE), run through it instead so the X11
    // positioning and window-type hints keep working.
    let event_loop_builder: Option<eframe::EventLoopBuilderHook> =
        mumbl_platform::x_display_available().then(|| {
            Box::new(
                |builder: &mut eframe::EventLoopBuilder<eframe::UserEvent>| {
                    use winit::platform::x11::EventLoopBuilderExtX11;
                    builder.with_x11();
                },
            ) as eframe::EventLoopBuilderHook
        });
    let options = eframe::NativeOptions {
        event_loop_builder,
        viewport: egui::ViewportBuilder::default()
            .with_icon(icon::app_icon())
            .with_app_id("io.mumbl.Mumbl")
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
        // Settings draws inside the overlay's frame, so with vsync each of the
        // two windows waits for its own vblank and both drop to half the
        // refresh rate. Frames are paced in `overlay::pace_frame` instead.
        glow_options: eframe::egui_glow::GlowConfiguration {
            vsync: false,
            ..Default::default()
        },
        ..Default::default()
    };
    // Once before the UI, so the first take or onboarding mic check uses it.
    shared.refresh_bluetooth_fallback();
    let result = eframe::run_native(
        "Mumbl",
        options,
        Box::new(move |cc| {
            fonts::install(&cc.egui_ctx);
            shared.set_context(cc.egui_ctx.clone());
            start_push_to_talk(shared.clone());
            shared.prewarm_worker(true);
            let idle = shared.clone();
            std::thread::spawn(move || {
                loop {
                    // Expired transcripts leave memory and disk even when nobody dictates.
                    if let Err(error) = idle.prune_history() {
                        idle.set_error(format!("remove old transcripts: {error:#}"));
                    }
                    std::thread::sleep(std::time::Duration::from_secs(30));
                    idle.unload_idle_worker();
                }
            });
            let audio = shared.clone();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    audio.refresh_bluetooth_fallback();
                }
            });
            Ok(Box::new(MumblApp::new(
                shared,
                InputShape::new(cc),
                monitor,
            )))
        }),
    );
    let _ = fs::remove_file(socket);
    result.map_err(|error| anyhow::anyhow!(error.to_string()))
}

impl MumblApp {
    fn new(
        shared: Arc<Shared>,
        input_shape: Option<InputShape>,
        monitor: Option<mumbl_platform::MonitorRect>,
    ) -> Self {
        let settings_cache = SettingsCache::new(&shared);
        Self {
            input_shape,
            monitor,
            resize_requested_at: None,
            placed: None,
            shared,
            replacement_from: String::new(),
            replacement_to: String::new(),
            vocabulary_draft: None,
            replacement_whole_word: true,
            profile_app: String::new(),
            profile_style: mumbl_core::AppStyle::Chat,
            try_input: String::new(),
            try_style: mumbl_core::AppStyle::Prose,
            history_query: String::new(),
            history_limit: overlay::HISTORY_PAGE,
            history_clear_armed: None,
            history_rewrite_job: None,
            pending_history_rewrite: None,
            ollama_model_query: String::new(),
            settings_open: false,
            hover_left_at: None,
            hover_expanded: false,
            hover_motion: hover::HoverMotion::new(),
            hover_buttons: std::array::from_fn(|_| hover::HoverMotion::new()),
            hover_label: None,
            hover_label_motion: hover::HoverMotion::new(),
            recording_from_hover: 0.0,
            recording_close_at: 0.0,
            scratchpad_open: false,
            scratchpad_focus: false,
            scratchpad_text: String::new(),
            scratchpad_undo: None,
            scratchpad_job: None,
            scratchpad_error: None,
            transform_menu_open: false,
            transform_menu_focused: false,
            transform_menu_target: None,
            mouse_recording: false,
            overlay_mode: OverlayMode::Idle,
            mode_since: std::time::Instant::now(),
            processing_exit: None,
            error_shown_at: None,
            wave: WaveAnimation::new(),
            meter: LevelMeter::new(),
            settings_page: SettingsPage::Dictation,
            settings_cache,
        }
    }
}
