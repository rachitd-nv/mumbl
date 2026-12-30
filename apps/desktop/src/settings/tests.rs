use super::onboarding::{Act, JOBS, Onboarding, SMOOTH, Score};
use super::*;
use crate::session::Shared;
use std::sync::Arc;
mod render;

const LONG_DEVICE: &str = "USB Audio Interface Analog Stereo Headset Microphone (USB-C Input 2)";

fn fixture(page: SettingsPage, device: &str) -> MumblApp {
    let mut shared = Shared::from_parts(
        UserConfig {
            has_dictated: true,
            ..UserConfig::default()
        },
        "/fixture/history.jsonl".into(),
        vec![],
        None,
        "Idle",
    );
    shared.config_path = "/home/demo/.config/mumbl/config.json".into();
    let shared = Arc::new(shared);
    shared.push_to_talk_ready.store(true, Ordering::SeqCst);
    let mut app = MumblApp::new(shared, None, None);
    app.settings_page = page;
    let sources = vec![mumbl_platform::AudioSource {
        id: "1".into(),
        name: "mic".into(),
        description: device.into(),
        monitor: false,
        unusable: false,
    }];

    let report = Some(mumbl_platform::CapabilityReport {
        os: "Linux".into(),
        architecture: "x86_64".into(),
        session_type: "x11".into(),
        desktop: "GNOME".into(),
        display: None,
        wayland_display: None,
        commands: ["parec", "pactl", "xclip", "xdotool", "wl-copy"]
            .into_iter()
            .map(|name| mumbl_platform::CommandCapability {
                name: name.into(),
                available: name != "wl-copy",
            })
            .collect(),
        audio_sources: sources,
        automatic_delivery: Some("x11-clipboard-paste".into()),
        runtime_dir: "/run/user/1000/mumbl".into(),
    });
    let desktop = feedback::Desktop {
        report,
        default_source: Some("mic".into()),
        snippets: "/home/demo/.local/share/mumbl/snippets".into(),
    };
    let models = feedback::Models {
        sizes: mumbl_asr::MODEL_PROFILES
            .iter()
            .map(|p| {
                let installed = p.name == mumbl_asr::DEFAULT_MODEL;
                (p.name.into(), installed.then_some(731_357_568))
            })
            .collect(),
        vad: Some(true),
        directory: "/home/demo/.local/share/mumbl/models".into(),
    };
    app.settings_cache.seed(desktop, models);
    app
}

fn whisper_fixture(page: SettingsPage, device: &str) -> MumblApp {
    let mut app = fixture(page, device);
    lock(&app.shared.config).model = mumbl_asr::WHISPER_TURBO_Q5.into();
    let sizes = &mut app.settings_cache.fixture_models().sizes;
    sizes.insert(mumbl_asr::PARAKEET_MODEL.into(), None);
    sizes.insert(mumbl_asr::WHISPER_TURBO_Q5.into(), Some(574_041_195));
    app
}

const DEFAULT: [u32; 2] = [780, 640];
const MIN: [u32; 2] = [620, 480];

#[test]
fn settings_opens_maximized_with_native_window_controls() {
    let window = settings_viewport();
    assert_eq!(window.maximized, Some(true));
    assert_ne!(window.fullscreen, Some(true));
    assert_eq!(window.decorations, Some(true));
    assert_eq!(window.resizable, Some(true));
    assert_ne!(window.close_button, Some(false));
}

fn populate(app: &MumblApp, count: usize) {
    let mut history = lock(&app.shared.history);
    let examples = [
        (
            "Notes",
            "The microphone test is ready. I'll send the recording after lunch.",
        ),
        ("Slack", "Can we move the design review to Thursday at 10?"),
        (
            "Mail",
            "Thanks for the feedback. I updated the installation guide and added a short example.",
        ),
        (
            "Notes",
            "Remember to check the audio levels before the next session.",
        ),
        (
            "Notes",
            "The recording from yesterday is in the shared folder.",
        ),
    ];
    for i in (0..count).rev() {
        let (name, text) = examples[i % examples.len()];
        history.push(crate::history::HistoryEntry {
            text: text.to_owned(),
            raw: if i == 0 {
                "the microphone test is ready i'll send the recording after lunch".into()
            } else {
                text.into()
            },
            at: 1_735_732_800_000 - i as i64 * 2_700_000,
            app: Some(name.into()),
            model: None,
            audio: None,
            raw_take: false,
            memory_only: true,
        });
    }
}

fn draw(
    app: &mut MumblApp,
    ctx: &egui::Context,
    size: [u32; 2],
    phase: SessionPhase,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    draw_scaled(app, ctx, size, phase, events, 1.)
}

fn draw_scaled(
    app: &mut MumblApp,
    ctx: &egui::Context,
    size: [u32; 2],
    phase: SessionPhase,
    events: Vec<egui::Event>,
    scale: f32,
) -> egui::FullOutput {
    let mut input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(size[0] as f32, size[1] as f32),
        )),
        time: Some(ctx.cumulative_frame_nr() as f64 * 0.25),
        events,
        ..Default::default()
    };
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .native_pixels_per_point = Some(scale);
    let shared = app.shared.clone();
    let mut clipboard = None;
    ctx.run_ui(input, |ui| {
        if clipboard.is_none() {
            clipboard = shared.reserve_clipboard(ui);
        }
        app.settings_ui(ui, ctx, phase);
    })
}

fn render_frame(
    app: &mut MumblApp,
    size: [u32; 2],
    phase: SessionPhase,
) -> (egui::Context, egui::FullOutput) {
    let ctx = egui::Context::default();
    crate::fonts::install(&ctx);
    let mut result = egui::FullOutput::default();
    for _ in 0..3 {
        result.append(draw(app, &ctx, size, phase, vec![]));
    }
    (ctx, result)
}

fn frame(
    app: &mut MumblApp,
    size: [u32; 2],
    phase: SessionPhase,
) -> (egui::Context, egui::FullOutput) {
    let (ctx, mut frame) = render_frame(app, size, phase);
    frame.textures_delta.clear();
    (ctx, frame)
}

fn labels(output: &egui::FullOutput) -> impl Iterator<Item = (&str, egui::Rect)> {
    output.shapes.iter().filter_map(|clipped| {
        if let egui::Shape::Text(t) = &clipped.shape {
            Some((t.galley.text(), t.galley.rect.translate(t.pos.to_vec2())))
        } else {
            None
        }
    })
}

fn label(output: &egui::FullOutput, text: &str) -> egui::Rect {
    labels(output)
        .find(|(s, _)| *s == text)
        .unwrap_or_else(|| {
            panic!(
                "Missing {text:?} in {:?}",
                labels(output).map(|(s, _)| s).collect::<Vec<_>>()
            )
        })
        .1
}

#[test]
fn every_daily_setting_fits_even_with_full_history() {
    let mut first = None;
    for count in [0, 5, 500] {
        let mut app = fixture(SettingsPage::Dictation, "Built-in Audio Analog Stereo");
        populate(&app, count);
        let (_, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
        let rows = [
            "Hold to dictate",
            "Shortcut mode",
            "Microphone",
            "Indicator",
            "Speech model",
            "Language",
            "Transcribe while recording",
            "How to dictate",
        ]
        .map(|title| label(&out, title));
        assert!(rows.windows(2).all(|r| r[0].bottom() < r[1].top()));
        assert!(rows[7].bottom() < 620.);
        assert!(!labels(&out).any(|(s, _)| matches!(s, "Delivery" | "Paste automatically")));
        assert_eq!(first.get_or_insert(rows), &rows);
        assert!(!labels(&out).any(|(s, _)| s.contains("microphone test")));
    }
}

#[test]
fn narrow_actions_and_long_values_stay_inside_the_pane() {
    for size in [MIN, DEFAULT, [1834, 1016]] {
        for page in SettingsPage::ALL
            .into_iter()
            .chain([SettingsPage::AllModels])
        {
            let mut app = fixture(page, LONG_DEVICE);
            let (_, out) = frame(&mut app, size, SessionPhase::Idle);
            for (text, r) in labels(&out) {
                assert!(
                    r.right() <= size[0] as f32 + 0.5 && r.left() >= 0.,
                    "{page:?} {size:?} {text:?} overflow {r:?}"
                );
            }
            if page == SettingsPage::Dictation {
                let name = label(&out, LONG_DEVICE);
                assert!(
                    name.right() < label(&out, "System default").left()
                        || name.bottom() < label(&out, "System default").top()
                );
            }
            if page == SettingsPage::AllModels {
                let action = label(&out, "In use");
                let details = label(&out, "731 MB");
                assert!(!details.intersects(action));
            }
        }
    }
}

#[test]
fn missing_model_has_one_download_and_cancel_takes_priority() {
    let mut app = fixture(SettingsPage::Dictation, "Studio");
    app.settings_cache
        .fixture_models()
        .sizes
        .insert(UserConfig::default().model, None);
    let (_, out) = frame(&mut app, MIN, SessionPhase::Idle);
    label(&out, "Setup needed");
    label(&out, "Parakeet Unified · 731 MB");
    label(&out, "All models");
    assert_eq!(labels(&out).filter(|(s, _)| *s == "Download").count(), 1);
    for phase in [
        SessionPhase::Recording,
        SessionPhase::Transcribing,
        SessionPhase::Finalizing,
        SessionPhase::Transforming,
    ] {
        let (_, out) = frame(&mut app, MIN, phase);
        label(&out, "Cancel");
        assert!(!labels(&out).any(|(s, _)| s == "Setup needed"));
    }
}

#[test]
fn dragging_a_file_explains_the_drop_and_the_result_stays_until_closed() {
    let mut app = fixture(SettingsPage::History, "Studio");
    let ctx = egui::Context::default();
    crate::fonts::install(&ctx);
    let hint = "Drop a recording to write its transcript beside it";
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(780., 640.),
        )),
        hovered_files: vec![egui::HoveredFile {
            path: Some("/tmp/talk.mp3".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| app.settings_ui(ui, &ctx, SessionPhase::Idle));
    out.textures_delta.clear();
    label(&out, hint);
    lock(&app.settings_cache.dropped).message = "Wrote /tmp/talk.txt".into();
    let (_, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    label(&out, "Wrote /tmp/talk.txt");
    assert!(!labels(&out).any(|(s, _)| s == hint));
    app.close_settings();
    let (_, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    assert!(!labels(&out).any(|(s, _)| s == "Wrote /tmp/talk.txt"));
}

#[test]
#[ignore = "requires libosmesa6 for software rendering"]
fn render_settings() {
    let mut passed = true;
    let mut menu_passed = true;
    let mut capture = |app: &mut MumblApp, name: &str, size, phase| {
        let (ctx, rendered) = render_frame(app, size, phase);
        passed &= render::paint(&ctx, rendered, size, name);
    };
    for page in SettingsPage::ALL
        .into_iter()
        .chain([SettingsPage::AllModels])
    {
        for size in [DEFAULT, MIN] {
            let mut app = fixture(page, "Built-in Audio Analog Stereo");
            if page == SettingsPage::History {
                populate(&app, 5);
            }
            capture(&mut app, page.title(), size, SessionPhase::Idle);
            if page == SettingsPage::History && size == DEFAULT {
                app.history_query = "recording".into();
                let target = feedback::Copied::History {
                    at: lock(&app.shared.history).last().unwrap().at,
                    epoch: app.settings_cache.history_epoch,
                };
                app.settings_cache.last_copy = Some((target, Instant::now()));
                capture(&mut app, "Copied", size, SessionPhase::Idle);
                lock(&app.settings_cache.dropped).message =
                    "Wrote /home/user/Recordings/standup.txt".into();
                capture(&mut app, "Dropped file", size, SessionPhase::Idle);
                lock(&app.settings_cache.dropped).message.clear();
                app.history_query.clear();
                {
                    let mut config = lock(&app.shared.config);
                    config.keep_history = true;
                    config.history_keep_for = mumbl_core::HistoryKeepFor::Week;
                }
                capture(&mut app, "History kept", size, SessionPhase::Idle);
                let mut menu = fixture(page, "Built-in Audio Analog Stereo");
                populate(&menu, 5);
                let snippets = tempfile::tempdir().unwrap();
                std::fs::write(snippets.path().join("snippet-1.wav"), b"RIFF").unwrap();
                menu.settings_cache.fixture_desktop().snippets = snippets.path().into();
                lock(&menu.shared.history).last_mut().unwrap().audio = Some("snippet-1.wav".into());
                let (ctx, rendered) = open_more_menu(&mut menu);
                menu_passed &= render::paint(&ctx, rendered, size, "History recording");
            }
            if page == SettingsPage::Dictation && size == MIN {
                let mode = mumbl_core::ShortcutMode::DoubleTapOnly;
                lock(&app.shared.config).set_shortcut_mode(mode);
                capture(&mut app, "Double-tap", size, SessionPhase::Idle);
                let mode = mumbl_core::ShortcutMode::HoldOrDoubleTap;
                lock(&app.shared.config).set_shortcut_mode(mode);
                capture(&mut app, "Hold or double-tap", size, SessionPhase::Idle);
            }
            if page == SettingsPage::Audio && size == DEFAULT {
                lock(&app.shared.config).sound_effects = true;
                capture(&mut app, "Sound cues", size, SessionPhase::Idle);
                lock(&app.shared.config).sound_effects = false;
                lock(&app.shared.config).recording_playback = mumbl_core::RecordingPlayback::Lower;
                capture(&mut app, "Lower playback", size, SessionPhase::Idle);
                lock(&app.shared.config).recording_playback = Default::default();
            }
            // Below the fold at the minimum size since the Sound cues card.
            if page == SettingsPage::Audio && size == DEFAULT {
                app.settings_cache.fixture_models().vad = Some(false);
                capture(&mut app, "Install Silero", size, SessionPhase::Idle);
            }
        }
    }
    for (name, prepare) in onboarding_frames() {
        let mut app = fixture(SettingsPage::Setup, "Studio microphone");
        prepare(&mut app);
        capture(&mut app, name, WINDOW, SessionPhase::Idle);
    }
    let mut app = fixture(SettingsPage::Setup, "Studio microphone");
    replying(&mut app);
    capture(
        &mut app,
        "Onboarding recording",
        WINDOW,
        SessionPhase::Recording,
    );
    let mut models = fixture(SettingsPage::AllModels, "Studio microphone");
    for (name, bytes) in [
        ("tiny.en", 77_704_715),
        (mumbl_asr::WHISPER_TURBO_Q5, 574_041_195),
        ("large-v3", 3_095_033_483),
        ("large-v3-turbo", 1_624_555_275),
    ] {
        models
            .settings_cache
            .fixture_models()
            .sizes
            .insert(name.into(), Some(bytes));
    }
    lock(&models.shared.config).language = Some("en".to_owned());
    capture(
        &mut models,
        "Installed models",
        [1080, 720],
        SessionPhase::Idle,
    );
    lock(&models.shared.config).language = Some("fr".into());
    lock(&models.shared.config).model = "large-v3-turbo".into();
    capture(&mut models, "Multilingual", DEFAULT, SessionPhase::Idle);
    lock(&models.shared.config).language = None;
    models.settings_cache.more_models = true;
    capture(&mut models, "More models", DEFAULT, SessionPhase::Idle);
    lock(&models.shared.config).model = "tiny.en".to_owned();
    capture(&mut models, "More models", MIN, SessionPhase::Idle);
    for size in [DEFAULT, MIN] {
        let mut app = fixture(SettingsPage::Dictation, LONG_DEVICE);
        app.settings_cache
            .fixture_models()
            .sizes
            .insert(UserConfig::default().model, None);
        capture(&mut app, "Setup", size, SessionPhase::Idle);
        app.shared.push_to_talk_ready.store(false, Ordering::SeqCst);
        capture(&mut app, "No keyboard", size, SessionPhase::Idle);
    }
    let mut app = fixture(SettingsPage::Dictation, "Studio microphone");
    {
        use crate::input::{HotkeyCapture, HotkeySlot};
        let mut config = lock(&app.shared.config);
        config.dictation_hotkey = "Mouse 4".parse().unwrap();
        config.raw_dictation_hotkey = "Ctrl+Alt+J".parse().ok();
        config.cancel_hotkey = "Shift+Super+Backspace".parse().unwrap();
        drop(config);
        capture(&mut app, "Shortcuts", [780, 800], SessionPhase::Idle);
        capture(&mut app, "Shortcuts", MIN, SessionPhase::Idle);
        let mut config = lock(&app.shared.config);
        config.dictation_hotkey = mumbl_core::Hotkey::default();
        config.raw_dictation_hotkey = None;
        config.cancel_hotkey = mumbl_core::Hotkey::ESCAPE;
        drop(config);
        use mumbl_core::hotkey::{ALT, CTRL, SHIFT, SUPER};
        for (name, modifiers, key, done) in [
            ("Shortcut waiting", 0, None, false),
            ("Shortcut held", CTRL | ALT, Some(36), false),
            ("Shortcut taken", CTRL | SHIFT, None, true),
            ("Shortcut typing", 0, Some(14), true),
            (
                "Shortcut widest",
                CTRL | ALT | SHIFT | SUPER,
                Some(14),
                false,
            ),
        ] {
            let mut recorder = HotkeyCapture::new(HotkeySlot::Dictation);
            (recorder.modifiers, recorder.key, recorder.done) = (modifiers, key, done);
            *lock(&app.shared.hotkey_capture) = Some(recorder);
            for size in [DEFAULT, MIN] {
                capture(&mut app, name, size, SessionPhase::Idle);
            }
        }
        *lock(&app.shared.hotkey_capture) = None;
        lock(&app.shared.config).dictation_hotkey = "Mouse 4".parse().unwrap();
        app.settings_cache.hotkey_saved = Some((HotkeySlot::Dictation, Instant::now()));
        capture(&mut app, "Shortcut saved", DEFAULT, SessionPhase::Idle);
    }
    let mut app = fixture(SettingsPage::Dictation, "Studio microphone");
    capture(&mut app, "Recording", DEFAULT, SessionPhase::Recording);
    lock(&app.shared.config).live_text = true;
    capture(&mut app, "Show words", DEFAULT, SessionPhase::Idle);
    lock(&app.shared.config).live_text = false;
    capture(&mut app, "Wide", [1834, 1016], SessionPhase::Idle);
    app.shared
        .set_error("Could not load the speech model. Open All models to repair it.");
    capture(&mut app, "Error", MIN, SessionPhase::Error);

    let mut app = fixture(SettingsPage::Dictation, "Studio microphone");
    lock(&app.shared.config).has_dictated = false;
    app.settings_cache.fixture_report().automatic_delivery = None;
    capture(&mut app, "Paste unavailable", DEFAULT, SessionPhase::Idle);

    let mut app = fixture(SettingsPage::Dictation, LONG_DEVICE);
    app.settings_cache
        .fixture_report()
        .audio_sources
        .push(mumbl_platform::AudioSource {
            name: "usb".into(),
            id: "2".into(),
            description: LONG_DEVICE.replace("Input 2", "Input 1"),
            monitor: false,
            unusable: false,
        });
    let (ctx, mut rendered) = render_frame(&mut app, DEFAULT, SessionPhase::Idle);
    let pos = label(&rendered, "System default").center();
    for pressed in [true, false] {
        rendered.append(draw(
            &mut app,
            &ctx,
            DEFAULT,
            SessionPhase::Idle,
            pointer(pos, pressed),
        ));
    }
    for _ in 0..3 {
        rendered.append(draw(&mut app, &ctx, DEFAULT, SessionPhase::Idle, vec![]));
    }
    passed &= render::paint(&ctx, rendered, DEFAULT, "Devices");

    for size in [MIN, DEFAULT] {
        let mut app = fixture(SettingsPage::Output, "Studio");
        app.try_input = "um see you tuesday I mean wednesday comma new line thanks".into();
        let (ctx, mut rendered) = render_frame(&mut app, size, SessionPhase::Idle);
        rendered.append(draw(
            &mut app,
            &ctx,
            size,
            SessionPhase::Idle,
            vec![
                egui::Event::PointerMoved(egui::pos2(410., 280.)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    phase: egui::TouchPhase::Move,
                    delta: egui::vec2(0., -2400.),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        ));
        for _ in 0..12 {
            rendered.append(draw(&mut app, &ctx, size, SessionPhase::Idle, vec![]));
        }
        label(&rendered, "No replacements yet.");
        passed &= render::paint(&ctx, rendered, size, "Rules");
    }

    let mut app = fixture(SettingsPage::Dictation, "Built-in Audio Analog Stereo");
    let ctx = egui::Context::default();
    crate::fonts::install(&ctx);
    let mut rendered = egui::FullOutput::default();
    for _ in 0..3 {
        rendered.append(draw_scaled(
            &mut app,
            &ctx,
            DEFAULT,
            SessionPhase::Idle,
            vec![],
            1.5,
        ));
    }
    assert_eq!(rendered.pixels_per_point, 1.5);
    passed &= render::paint(&ctx, rendered, [1170, 960], "Scaled");
    assert!(
        passed && menu_passed,
        "Review actuals and diffs in target/settings/screens"
    );
}

fn input(app: &mut MumblApp, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let mut out = draw(app, ctx, DEFAULT, SessionPhase::Idle, events);
    out.textures_delta.clear();
    out
}

fn pointer(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
    vec![
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        },
    ]
}

fn click(app: &mut MumblApp, ctx: &egui::Context, pos: egui::Pos2) -> egui::FullOutput {
    for pressed in [true, false] {
        input(app, ctx, pointer(pos, pressed));
    }
    input(app, ctx, vec![])
}

fn key(app: &mut MumblApp, ctx: &egui::Context, key: egui::Key) -> egui::FullOutput {
    input(
        app,
        ctx,
        [true, false]
            .map(|pressed| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .to_vec(),
    );
    input(app, ctx, vec![])
}

fn assert_recommended(out: &egui::FullOutput, model: &str) {
    let badge = label(out, "Recommended");
    assert_eq!(labels(out).filter(|(s, _)| *s == "Recommended").count(), 1);
    assert!(labels(out).any(|(s, rect)| {
        s == model && (rect.left() - badge.left()).abs() < 1. && rect.top() > badge.bottom()
    }));
}

#[test]
fn model_comparison_features_parakeet_and_keeps_every_whisper_choice() {
    let mut app = fixture(SettingsPage::AllModels, "Studio");
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let more = label(&out, "7 more models");
    let profiles = mumbl_asr::MODEL_PROFILES;
    let featured = ["Parakeet Unified", "Whisper Turbo Q5", "Whisper Large v3"];
    assert_recommended(&out, "Parakeet Unified");
    assert!(label(&out, "In use").right() < label(&out, "Download 574 MB").left());
    label(&out, "English");
    for p in profiles {
        assert_eq!(
            labels(&out).any(|(s, _)| s == p.label),
            featured.contains(&p.label),
            "{}",
            p.label
        );
    }
    label(&out, "English only");
    label(&out, "Download 3.1 GB");
    assert!(!labels(&out).any(|(s, _)| matches!(s, "Remove model" | "Verify / repair")));
    click(&mut app, &ctx, more.center());
    let expanded = input(&mut app, &ctx, vec![]);
    label(&expanded, "More models");
    for p in profiles.iter().filter(|p| !featured.contains(&p.label)) {
        label(&expanded, p.label);
    }
    assert!(!labels(&expanded).any(|(s, _)| s == "Whisper Large v3"));
    let closed = key(&mut app, &ctx, egui::Key::Escape);
    let more = label(&closed, "7 more models").center();
    let focus = ctx.memory(|m| m.focused()).unwrap();
    assert!(ctx.read_response(focus).unwrap().rect.contains(more));
    assert_eq!(app.settings_page, SettingsPage::AllModels);
    assert!(!labels(&closed).any(|(s, _)| s == "Whisper Tiny"));
    assert_eq!(lock(&app.shared.config).model, mumbl_asr::DEFAULT_MODEL);
}

#[test]
fn model_chooser_respects_language_and_surfaces_parakeet_repairs() {
    let mut app = whisper_fixture(SettingsPage::AllModels, "Studio");
    lock(&app.shared.config).language = Some("fr".into());
    let (_, out) = frame(&mut app, MIN, SessionPhase::Idle);
    label(&out, "French");
    assert_recommended(&out, "Whisper Turbo Q5");
    label(&out, "Whisper Turbo");
    assert!(!labels(&out).any(|(s, _)| s == "Parakeet Unified"));
    app.settings_cache.more_models = true;
    let (_, out) = frame(&mut app, MIN, SessionPhase::Idle);
    label(&out, "Parakeet Unified");
    label(&out, "Download 731 MB");

    app.settings_cache.more_models = false;
    let name = mumbl_asr::PARAKEET_MODEL;
    lock(&app.shared.config).model = name.into();
    app.settings_cache
        .fixture_models()
        .sizes
        .insert(name.into(), Some(731_357_568));
    let (_, out) = frame(&mut app, MIN, SessionPhase::Idle);
    label(&out, "English");
    assert_recommended(&out, "Parakeet Unified");
    assert!(label(&out, "In use").right() < label(&out, "Whisper Turbo Q5").left());
    assert!(label(&out, "7 more models").bottom() < MIN[1] as f32);
    assert_eq!(lock(&app.shared.config).language.as_deref(), Some("fr"));
    app.shared.model_load_failed.store(true, Ordering::SeqCst);
    let (_, out) = frame(&mut app, MIN, SessionPhase::Idle);
    label(&out, "Verify / repair");
    assert!(!labels(&out).any(|(s, _)| s == "In use"));
}

#[test]
fn multilingual_parakeet_shows_detected_language_and_keeps_the_saved_one() {
    let mut app = fixture(SettingsPage::Dictation, "Studio");
    {
        let mut config = lock(&app.shared.config);
        config.model = mumbl_asr::PARAKEET_V3_MODEL.into();
        config.language = Some("ja".into());
    }
    let (_, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    label(&out, "Detected automatically");
    label(&out, "Parakeet detects one of 25 European languages.");
    assert!(!labels(&out).any(|(s, _)| s == "Japanese"));
    assert_eq!(lock(&app.shared.config).language.as_deref(), Some("ja"));
}

#[test]
fn model_chooser_keeps_the_active_model_in_view_when_language_changes() {
    let mut config = UserConfig {
        language: Some("fr".into()),
        model: mumbl_asr::PARAKEET_MODEL.into(),
        ..Default::default()
    };
    assert!(model::selection_is_featured(&config));
    config.model = "large-v3-turbo".into();
    assert!(model::selection_is_featured(&config));
    config.language = None;
    assert!(!model::selection_is_featured(&config));
}

#[test]
fn model_actions_close_before_the_dialog_and_cannot_remove_the_active_model() {
    let mut app = fixture(SettingsPage::AllModels, "Studio");
    app.settings_cache
        .fixture_models()
        .sizes
        .insert("large-v3".into(), Some(3_100_000_000));
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let manage = label(&out, "In use").right_center() + egui::vec2(20., 0.);
    click(&mut app, &ctx, manage);
    let active = input(&mut app, &ctx, vec![]);
    label(&active, "Verify / repair");
    assert!(!labels(&active).any(|(s, _)| s == "Remove model"));
    let out = key(&mut app, &ctx, egui::Key::Escape);
    assert_eq!(app.settings_page, SettingsPage::AllModels);
    assert!(!egui::Popup::is_any_open(&ctx));
    let manage = label(&out, "Use").right_center() + egui::vec2(30., 0.);
    click(&mut app, &ctx, manage);
    let other = input(&mut app, &ctx, vec![]);
    label(&other, "Repair and use");
    label(&other, "Remove model");
    let mut recording = draw(&mut app, &ctx, DEFAULT, SessionPhase::Recording, vec![]);
    recording.textures_delta.clear();
    label(&recording, "Cancel");
    assert!(!labels(&recording).any(|(s, _)| s == "Remove model"));
    assert!(!egui::Popup::is_any_open(&ctx));
}

#[test]
fn model_switch_to_english_closes_the_open_language_picker() {
    let mut app = whisper_fixture(SettingsPage::AllModels, "Studio");
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    assert_recommended(&out, "Parakeet Unified");
    assert!(label(&out, "Download 731 MB").right() < label(&out, "In use").left());
    click(&mut app, &ctx, label(&out, "Any language").center());
    assert!(egui::Popup::is_any_open(&ctx));
    lock(&app.shared.config).model = "tiny.en".into();
    app.settings_cache
        .fixture_models()
        .sizes
        .insert("tiny.en".into(), Some(75_000_000));
    let english = input(&mut app, &ctx, vec![]);
    assert!(!egui::Popup::is_any_open(&ctx));
    assert!(!labels(&english).any(|(s, _)| s == "Detect automatically"));
    assert_eq!(lock(&app.shared.config).language, None);
    assert_eq!(app.settings_page, SettingsPage::AllModels);
}

#[test]
fn model_chooser_surfaces_english_selection_and_repair_at_minimum_size() {
    let mut app = fixture(SettingsPage::AllModels, "Studio");
    lock(&app.shared.config).model = "tiny.en".into();
    app.settings_cache
        .fixture_models()
        .sizes
        .insert("tiny.en".into(), Some(75_000_000));
    let (_, out) = frame(&mut app, MIN, SessionPhase::Idle);
    label(&out, "Whisper Tiny in use");
    assert!(label(&out, "7 more models").bottom() < MIN[1] as f32);
    app.shared.model_load_failed.store(true, Ordering::SeqCst);
    let (_, out) = frame(&mut app, MIN, SessionPhase::Idle);
    label(&out, "Repair Whisper Tiny");
    app.settings_cache.more_models = true;
    let (_, out) = frame(&mut app, MIN, SessionPhase::Idle);
    label(&out, "Verify / repair");
    assert!(label(&out, "Whisper Medium").bottom() < MIN[1] as f32);
    assert!(!labels(&out).any(|(s, _)| s == "In use"));
}

#[test]
fn model_error_is_reachable_after_scrolling_more_models() {
    let mut app = fixture(SettingsPage::AllModels, "Studio");
    app.settings_cache.more_models = true;
    let error = "Model download failed. ".repeat(50);
    app.shared.set_error(&error);
    let (ctx, out) = frame(&mut app, MIN, SessionPhase::Idle);
    let start = label(&out, &error).top();
    let title = label(&out, "More models");
    let reveal = labels(&out)
        .find(|(s, r)| *s == "View error" && title.y_range().contains(r.center().y))
        .unwrap()
        .1
        .center();
    let mut update = |events| {
        let mut frame = draw(&mut app, &ctx, MIN, SessionPhase::Idle, events);
        frame.textures_delta.clear();
        frame
    };
    update(vec![
        egui::Event::PointerMoved(egui::pos2(400., 260.)),
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            phase: egui::TouchPhase::Move,
            delta: egui::vec2(0., -1300.),
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    for _ in 0..8 {
        update(vec![]);
    }
    // Seven rows scroll the error out of view entirely.
    assert!(
        labels(&update(vec![]))
            .find(|(s, _)| *s == error)
            .is_none_or(|(_, r)| r.top() < start - 30.)
    );
    for pressed in [true, false] {
        update(pointer(reveal, pressed));
    }
    for _ in 0..8 {
        update(vec![]);
    }
    assert!((label(&update(vec![]), &error).top() - start).abs() < 1.);
}

#[test]
fn model_dialog_closes_without_activating_the_control_underneath() {
    let mut app = fixture(SettingsPage::AllModels, "Studio");
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let nav = label(&out, "Dictation").center();
    click(&mut app, &ctx, nav);
    assert_eq!(app.settings_page, SettingsPage::Dictation);
    app.navigate(SettingsPage::AllModels);
    let out = input(&mut app, &ctx, vec![]);
    let close = egui::pos2(725., label(&out, "Speech model for").center().y);
    click(&mut app, &ctx, close);
    assert_eq!(app.settings_page, SettingsPage::Dictation);
    assert!(!app.settings_cache.more_models);
}

#[test]
fn sidebar_navigation_and_model_back_return_to_the_right_control() {
    let mut app = fixture(SettingsPage::Dictation, "Studio");
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let catalog = click(&mut app, &ctx, label(&out, "Parakeet Unified").center());
    assert_eq!(app.settings_page, SettingsPage::AllModels);
    label(&catalog, "In use");
    let dictation = key(&mut app, &ctx, egui::Key::Escape);
    assert_eq!(app.settings_page, SettingsPage::Dictation);
    let focus = ctx.memory(|m| m.focused()).unwrap();
    assert!(
        ctx.read_response(focus)
            .unwrap()
            .rect
            .contains(label(&dictation, "Parakeet Unified").center())
    );
    let history = click(&mut app, &ctx, label(&dictation, "History").center());
    label(&history, "Keep transcripts after quitting");
    assert_eq!(app.settings_page, SettingsPage::History);
    app.open_settings(&ctx);
    app.navigate(SettingsPage::Transforms);
    app.open_settings(&ctx);
    assert_eq!(app.settings_page, SettingsPage::Transforms);
    app.close_settings();
    app.open_settings(&ctx);
    assert_eq!(app.settings_page, SettingsPage::Dictation);
}

#[test]
fn keyboard_picker_returns_focus_without_selecting_a_device() {
    let mut app = fixture(SettingsPage::Dictation, LONG_DEVICE);
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let trigger = label(&out, "System default").center();
    let opened = click(&mut app, &ctx, trigger);
    assert!(egui::Popup::is_any_open(&ctx));
    assert!(labels(&opened).any(|(s, _)| s.contains("System default · USB Audio")));
    key(&mut app, &ctx, egui::Key::Escape);
    assert!(!egui::Popup::is_any_open(&ctx));
    let focused = ctx.memory(|m| m.focused()).unwrap();
    assert!(ctx.read_response(focused).unwrap().rect.contains(trigger));
    assert_eq!(lock(&app.shared.config).microphone, None);
}

#[test]
fn failed_opt_out_still_clears_history_and_stops_saving() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let mut shared = Shared::from_parts(
        UserConfig {
            keep_history: true,
            save_audio_snippets: true,
            screen_context: true,
            ..UserConfig::default()
        },
        path.clone(),
        vec![],
        None,
        "Idle",
    );
    shared.config_path = dir.path().to_owned();
    let mut app = MumblApp::new(Arc::new(shared), None, None);
    let transcript = mumbl_core::Transcript {
        session_id: 1,
        cleaned: "private".into(),
        raw: "private".into(),
        raw_take: false,
    };
    app.shared.remember(&transcript, None, None, None, true);
    assert!(std::fs::read_to_string(&path).unwrap().contains("private"));
    std::fs::write(path.with_extension("jsonl.tmp"), "private").unwrap();
    app.set_retention(false);
    assert!(!lock(&app.shared.config).keep_history);
    assert!(lock(&app.shared.error).is_some());
    assert!(lock(&app.shared.history).is_empty());
    // Turning off Keep transcripts also drops the in-memory copy-last source.
    assert!(
        app.shared
            .last_text()
            .unwrap_err()
            .to_string()
            .contains("no transcript")
    );
    app.shared.remember(&transcript, None, None, None, true);
    assert!(lock(&app.shared.history)[0].memory_only);
    assert!(!path.exists() && !path.with_extension("jsonl.tmp").exists());
    assert!(
        app.shared
            .update_config(|c| {
                c.save_audio_snippets = false;
                c.screen_context = false;
            })
            .is_err()
    );
    let config = lock(&app.shared.config);
    assert!(!config.save_audio_snippets && !config.screen_context);
}

#[test]
fn history_confirmation_cannot_clear_a_new_arrival() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let shared = Shared::from_parts(UserConfig::default(), path.clone(), vec![], None, "Idle");
    std::fs::write(&path, "old entry").unwrap();
    let mut app = MumblApp::new(Arc::new(shared), None, None);
    assert!(app.settings_cache.retry_clear);
    let rev = app.shared.history_revision.load(Ordering::SeqCst);
    app.history_clear_armed = Some((Instant::now(), rev));
    let transcript = mumbl_core::Transcript {
        session_id: 1,
        cleaned: "new arrival".into(),
        raw: "new arrival".into(),
        raw_take: false,
    };
    app.shared.remember(&transcript, None, None, None, false);
    assert!(app.shared.clear_history(Some(rev)).is_err());
    assert_eq!(lock(&app.shared.history).len(), 1);
    assert!(path.is_file());
    app.settings_page = SettingsPage::History;
    app.navigate(SettingsPage::Audio);
    assert!(app.history_clear_armed.is_none());
}

#[test]
fn close_commits_only_the_vocabulary_draft() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = fixture(SettingsPage::Output, "Studio");
    let path = dir.path().join("config.json");
    Arc::get_mut(&mut app.shared).unwrap().config_path = path.clone();
    app.vocabulary_draft = Some("  Vim, Kdenlive\n, ".into());
    app.shared
        .update_config(|c| c.model = "tiny.en".into())
        .unwrap();
    app.close_settings();
    let persisted: UserConfig = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(persisted.vocabulary, ["Vim", "Kdenlive"]);
    assert_eq!(persisted.model, "tiny.en");
}

#[test]
fn keyboard_selects_the_focused_device_and_saves_only_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = fixture(SettingsPage::Dictation, LONG_DEVICE);
    let path = dir.path().join("config.json");
    Arc::get_mut(&mut app.shared).unwrap().config_path = path.clone();
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    click(&mut app, &ctx, label(&out, "System default").center());
    key(&mut app, &ctx, egui::Key::ArrowDown);
    let selection = key(&mut app, &ctx, egui::Key::Enter);
    assert!(!egui::Popup::is_any_open(&ctx));
    assert_eq!(lock(&app.shared.config).microphone.as_deref(), Some("mic"));
    let saved: UserConfig = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.microphone.as_deref(), Some("mic"));
    label(&selection, LONG_DEVICE);
}

#[test]
fn escape_used_by_the_global_listener_does_not_also_leave_models() {
    let mut app = fixture(SettingsPage::AllModels, "Studio");
    lock(&app.shared.config).set_shortcut_mode(mumbl_core::ShortcutMode::Tap);
    let (ctx, _) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    lock(&app.shared.machine).start().unwrap();
    crate::input::cancel_from_shortcut(&app.shared);
    assert_eq!(lock(&app.shared.machine).phase(), SessionPhase::Cancelled);
    key(&mut app, &ctx, egui::Key::Escape);
    assert_eq!(app.settings_page, SettingsPage::AllModels);
    *lock(&app.shared.escape_cancelled_at) = Some(Instant::now() - Duration::from_secs(1));
    key(&mut app, &ctx, egui::Key::Escape);
    assert_eq!(app.settings_page, SettingsPage::Dictation);

    // Hold mode with Escape cancels on: a recording keeps the dialog open too.
    let mut app = fixture(SettingsPage::AllModels, "Studio");
    lock(&app.shared.config).cancel_any_mode = true;
    let (ctx, _) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let escape_while_recording = |app: &mut MumblApp| {
        let events = [true, false].map(|pressed| egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        for events in [events.to_vec(), vec![]] {
            draw(app, &ctx, DEFAULT, SessionPhase::Recording, events)
                .textures_delta
                .clear();
        }
    };
    escape_while_recording(&mut app);
    assert_eq!(app.settings_page, SettingsPage::AllModels);
    lock(&app.shared.config).cancel_any_mode = false;
    escape_while_recording(&mut app);
    assert_eq!(app.settings_page, SettingsPage::Dictation);
}

#[test]
fn copy_icon_keeps_its_focus_and_only_confirms_the_completed_row() {
    let mut app = fixture(SettingsPage::History, "Studio");
    populate(&app, 2);
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    assert!(!labels(&out).any(|(s, _)| s == "Copy"));
    let meta = labels(&out)
        .find(|(s, _)| s.ends_with("·  Notes"))
        .unwrap()
        .1;
    let button = (0..25)
        .find_map(|_| {
            key(&mut app, &ctx, egui::Key::Tab);
            let focused = ctx.read_response(ctx.memory(|m| m.focused())?)?;
            (focused.rect.right() > meta.right()
                && focused.rect.y_range().contains(meta.center().y))
            .then_some(focused)
        })
        .expect("the first transcript's copy icon should be reachable by Tab");
    assert_eq!(button.rect.size(), egui::Vec2::splat(ICON_BUTTON_SIZE));
    let at = lock(&app.shared.history).last().unwrap().at;
    let target = feedback::Copied::History {
        at,
        epoch: app.settings_cache.history_epoch,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    app.settings_cache.pending_copy = Some(rx);
    input(&mut app, &ctx, vec![]);
    assert!(!app.settings_cache.recently_copied(target));
    tx.send(target).unwrap();
    let copied = input(&mut app, &ctx, vec![]);
    assert!(!labels(&copied).any(|(s, _)| matches!(s, "Copy" | "Copied")));
    assert_eq!(ctx.memory(|m| m.focused()), Some(button.id));
    assert_eq!(ctx.read_response(button.id).unwrap().rect, button.rect);
    assert!(app.settings_cache.recently_copied(target));
    assert!(
        !app.settings_cache
            .recently_copied(feedback::Copied::History {
                at: lock(&app.shared.history).first().unwrap().at,
                epoch: app.settings_cache.history_epoch,
            })
    );
    assert!(
        !app.settings_cache
            .recently_copied(feedback::Copied::History {
                at,
                epoch: app.settings_cache.history_epoch + 1,
            })
    );
    // An intervening frame must still schedule the reset while the app is idle.
    app.settings_cache.last_copy.as_mut().unwrap().1 -= Duration::from_millis(500);
    let idle = input(&mut app, &ctx, vec![]);
    assert!(idle.viewport_output[&egui::ViewportId::ROOT].repaint_delay <= Duration::from_secs(1));
    app.settings_cache.last_copy.as_mut().unwrap().1 -= Duration::from_secs(1);
    input(&mut app, &ctx, vec![]);
    assert!(!app.settings_cache.recently_copied(target));

    // A retry that loses the clipboard reservation must not show a checkmark.
    let shared = app.shared.clone();
    let _delivery = shared.begin_delivery();
    key(&mut app, &ctx, egui::Key::Enter);
    if let Some(rx) = &app.settings_cache.pending_copy {
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ));
    }
    input(&mut app, &ctx, vec![]);
    assert!(
        lock(&shared.error)
            .as_deref()
            .unwrap()
            .contains("delivering")
    );
    assert!(app.settings_cache.last_copy.is_none());
}

#[test]
fn clear_search_restores_the_list_and_returns_focus_to_the_field() {
    let mut app = fixture(SettingsPage::History, "Studio");
    populate(&app, 2);
    app.history_query = "No match".into();
    app.history_limit = 60;
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    label(&out, "No transcripts match your search.");
    let search = egui::Id::new("settings-history-search");
    ctx.memory_mut(|m| m.request_focus(search));
    key(&mut app, &ctx, egui::Key::Tab);
    let clear = ctx
        .read_response(ctx.memory(|m| m.focused()).unwrap())
        .unwrap();
    assert_eq!(clear.rect.size(), egui::Vec2::splat(ICON_BUTTON_SIZE));
    let out = click(&mut app, &ctx, clear.rect.center());
    label(&out, "Can we move the design review to Thursday at 10?");
    assert!(app.history_query.is_empty());
    assert_eq!(app.history_limit, crate::overlay::HISTORY_PAGE);
    assert_eq!(ctx.memory(|m| m.focused()), Some(search));
    assert_eq!(lock(&app.shared.history).len(), 2);
}

#[test]
fn filtered_history_confirmation_counts_every_entry_and_expires() {
    let mut app = fixture(SettingsPage::History, "Studio");
    populate(&app, 31);
    app.history_query = "Thursday".into();
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    label(&out, "31 transcripts");
    let armed = click(&mut app, &ctx, label(&out, "Clear all…").center());
    label(&armed, "Clear all 31 transcripts from this session?");
    app.history_clear_armed.as_mut().unwrap().0 -= Duration::from_secs(5);
    let expired = input(&mut app, &ctx, vec![]);
    label(&expired, "Clear all…");
    assert!(app.history_clear_armed.is_none());
    assert_eq!(lock(&app.shared.history).len(), 31);
}

#[test]
fn audio_link_restores_focus_and_reveals_the_target() {
    let mut app = fixture(SettingsPage::Audio, "Studio");
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let dictation = click(&mut app, &ctx, label(&out, "Change microphone").center());
    assert_eq!(app.settings_page, SettingsPage::Dictation);
    let id = ctx.memory(|m| m.focused()).unwrap();
    assert!(
        ctx.read_response(id)
            .unwrap()
            .rect
            .contains(label(&dictation, "System default").center())
    );
}

#[test]
fn holding_a_key_cannot_confirm_its_own_history_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = fixture(SettingsPage::History, "Studio");
    app.shared = Arc::new(Shared::from_parts(
        UserConfig::default(),
        dir.path().join("history.jsonl"),
        Vec::new(),
        None,
        "Idle",
    ));
    Arc::get_mut(&mut app.shared).unwrap().config_path = dir.path().join("config.json");
    populate(&app, 3);
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let clear = label(&out, "Clear all…").center();
    for _ in 0..25 {
        key(&mut app, &ctx, egui::Key::Tab);
        if ctx
            .memory(|m| m.focused())
            .and_then(|id| ctx.read_response(id))
            .is_some_and(|r| r.rect.contains(clear))
        {
            break;
        }
    }
    for repeat in [false, true, true] {
        input(
            &mut app,
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(app.history_clear_armed.is_some());
        assert_eq!(lock(&app.shared.history).len(), 3);
    }
}

#[test]
fn history_search_keeps_focus_when_notices_change() {
    let mut app = fixture(SettingsPage::History, "Studio");
    populate(&app, 5);
    app.shared.notify("Transcript copied to the clipboard.");
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    click(&mut app, &ctx, label(&out, "Search transcripts").center());
    input(&mut app, &ctx, vec![egui::Event::Text("Thu".into())]);
    *lock(&app.shared.notice) = None;
    app.shared.set_error("Check microphone access.");
    input(&mut app, &ctx, vec![egui::Event::Text("rsday".into())]);
    assert_eq!(app.history_query, "Thursday");
}

#[test]
fn messages_never_move_page_controls() {
    let first = [
        (SettingsPage::Dictation, "Hold to dictate"),
        (SettingsPage::Audio, "Avoid Bluetooth microphones"),
        (SettingsPage::Output, "Smart punctuation"),
        (SettingsPage::Transforms, "Enable transforms"),
        (SettingsPage::History, "Keep transcripts after quitting"),
        (SettingsPage::Diagnostics, "Capabilities"),
    ];
    let error = "Model download failed. ".repeat(50);
    for (page, control) in first {
        for size in [MIN, DEFAULT] {
            let mut app = fixture(page, "Studio");
            let (ctx, out) = frame(&mut app, size, SessionPhase::Idle);
            let at = label(&out, control);
            let check = |app: &mut MumblApp, phase, message: Option<&str>| {
                let mut out = draw(app, &ctx, size, phase, vec![]);
                out.textures_delta.clear();
                assert_eq!(label(&out, control), at, "{page:?} {size:?} {message:?}");
                if let Some(message) = message {
                    let shown = label(&out, message);
                    assert!(shown.top() > at.bottom(), "{page:?} {message:?} {shown:?}");
                }
            };
            app.shared.notify("File path copied.");
            check(&mut app, SessionPhase::Idle, Some("File path copied."));
            *lock(&app.shared.notice) = None;
            check(&mut app, SessionPhase::Idle, None);
            check(&mut app, SessionPhase::Recording, None);
            lock(&app.settings_cache.dropped).message = "Wrote /tmp/talk.txt".into();
            check(&mut app, SessionPhase::Idle, Some("Wrote /tmp/talk.txt"));
            lock(&app.settings_cache.dropped).message.clear();
            app.shared.set_error(&error);
            check(&mut app, SessionPhase::Idle, Some(&error));
        }
    }
}

#[test]
fn focusing_dismiss_scrolls_the_message_and_not_the_page() {
    for count in [1, 50] {
        let mut app = fixture(SettingsPage::Audio, "Studio");
        app.shared
            .set_error("Model download failed. ".repeat(count));
        let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
        let control = "Avoid Bluetooth microphones";
        let at = label(&out, control);
        let focused = |ctx: &egui::Context| {
            let id = ctx.memory(|m| m.focused())?;
            Some(ctx.read_response(id)?.rect)
        };
        let mut out = out;
        for _ in 0..12 {
            out = key(&mut app, &ctx, egui::Key::Tab);
            let dismiss = labels(&out).find(|(s, _)| *s == "Dismiss");
            if dismiss.is_some_and(|(_, r)| focused(&ctx).is_some_and(|f| f.contains(r.center()))) {
                break;
            }
        }
        for _ in 0..8 {
            out = input(&mut app, &ctx, vec![]);
        }
        let dismiss = label(&out, "Dismiss");
        assert!(focused(&ctx).unwrap().contains(dismiss.center()));
        assert!(dismiss.bottom() < DEFAULT[1] as f32 - 8., "{dismiss:?}");
        assert_eq!(label(&out, control), at, "{count}");
    }
}

#[test]
fn a_page_scrolled_to_its_end_stays_put_when_a_message_goes() {
    for (page, row) in [
        (SettingsPage::Audio, "No saved audio snippet yet."),
        (SettingsPage::Output, "Sample sentence"),
    ] {
        for size in [MIN, DEFAULT] {
            let mut app = fixture(page, "Studio");
            app.shared.notify("File path copied.");
            let (ctx, _) = frame(&mut app, size, SessionPhase::Idle);
            let end = *row_after(&mut app, &ctx, size, row, -9000.).last().unwrap();
            assert!(end.is_some());
            *lock(&app.shared.notice) = None;
            let after = row_after(&mut app, &ctx, size, row, 0.);
            assert!(
                after.iter().all(|top| *top == end),
                "{page:?} {end:?} {after:?}"
            );
            // The blank space goes once scrolled past, back to the normal end.
            row_after(&mut app, &ctx, size, row, 300.);
            let normal = *row_after(&mut app, &ctx, size, row, -9000.).last().unwrap();
            assert!(normal > end, "{page:?} {end:?} {normal:?}");
        }
    }
}

/// Draws a page scrolled by `wheel` and returns where `row` settles, if shown.
fn row_after(
    app: &mut MumblApp,
    ctx: &egui::Context,
    size: [u32; 2],
    row: &str,
    wheel: f32,
) -> Vec<Option<f32>> {
    let mut events = vec![
        egui::Event::PointerMoved(egui::pos2(400., 200.)),
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            phase: egui::TouchPhase::Move,
            delta: egui::vec2(0., wheel),
            modifiers: egui::Modifiers::NONE,
        },
    ];
    let mut tops = vec![];
    for _ in 0..12 {
        let mut out = draw(
            app,
            ctx,
            size,
            SessionPhase::Idle,
            std::mem::take(&mut events),
        );
        out.textures_delta.clear();
        tops.push(labels(&out).find(|(s, _)| *s == row).map(|(_, r)| r.top()));
    }
    tops
}

#[test]
fn space_left_by_a_message_belongs_to_its_page_and_window() {
    let row = "No saved audio snippet yet.";
    let error = "Model download failed. ".repeat(50);
    let scrolled = || {
        let mut app = fixture(SettingsPage::Audio, "Studio");
        app.shared.set_error(&error);
        let (ctx, _) = frame(&mut app, MIN, SessionPhase::Idle);
        let top = *row_after(&mut app, &ctx, MIN, row, -9000.).last().unwrap();
        assert!(top.is_some());
        (app, ctx, top)
    };
    // A taller window keeps the last row in view.
    let (mut app, ctx, _) = scrolled();
    let tops = row_after(&mut app, &ctx, [620, 720], row, 0.);
    assert!(
        tops.iter().all(|top| *top == tops[0] && top.is_some()),
        "{tops:?}"
    );
    // Leaving the page and coming back doesn't move it.
    let (mut app, ctx, top) = scrolled();
    *lock(&app.shared.error) = None;
    row_after(&mut app, &ctx, MIN, row, 0.);
    app.navigate(SettingsPage::Dictation);
    row_after(&mut app, &ctx, MIN, row, 0.);
    app.navigate(SettingsPage::Audio);
    let tops = row_after(&mut app, &ctx, MIN, row, 0.);
    assert!(tops.iter().all(|t| *t == top), "{top:?} {tops:?}");
    // Neither does the model comparison, which hides the message for a while.
    let mut app = fixture(SettingsPage::Dictation, "Studio");
    app.shared.set_error(&error);
    let (ctx, _) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let top = *row_after(&mut app, &ctx, DEFAULT, "Not set", -9000.)
        .last()
        .unwrap();
    assert!(top.is_some());
    app.navigate(SettingsPage::AllModels);
    row_after(&mut app, &ctx, DEFAULT, "Not set", 0.);
    app.navigate(SettingsPage::Dictation);
    let tops = row_after(&mut app, &ctx, DEFAULT, "Not set", 0.);
    assert!(tops.iter().all(|t| *t == top), "{top:?} {tops:?}");
    // A page that empties shows its first row again.
    let first = "Keep transcripts after quitting";
    let mut app = fixture(SettingsPage::History, "Studio");
    let (_, out) = frame(&mut app, MIN, SessionPhase::Idle);
    let top = label(&out, first).top();
    populate(&app, 5);
    app.shared.set_error(&error);
    let (ctx, _) = frame(&mut app, MIN, SessionPhase::Idle);
    row_after(&mut app, &ctx, MIN, row, -9000.);
    *lock(&app.shared.error) = None;
    row_after(&mut app, &ctx, MIN, row, 0.);
    lock(&app.shared.history).clear();
    let tops = row_after(&mut app, &ctx, MIN, first, 0.);
    assert_eq!(*tops.last().unwrap(), Some(top), "{tops:?}");
}

#[test]
fn page_keys_scroll_a_long_message_and_not_the_page() {
    let mut app = fixture(SettingsPage::Audio, "Studio");
    let files: Vec<_> = (1..=30).map(|i| format!("Wrote {i}.txt")).collect();
    let files = files.join("\n");
    lock(&app.settings_cache.dropped).message = files.clone();
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let control = "Avoid Bluetooth microphones";
    let (start, at) = (label(&out, &files), label(&out, control));
    assert!(start.bottom() > DEFAULT[1] as f32);
    for _ in 0..3 {
        key(&mut app, &ctx, egui::Key::PageDown);
    }
    let mut out = input(&mut app, &ctx, vec![]);
    for _ in 0..12 {
        out = input(&mut app, &ctx, vec![]);
    }
    assert!(label(&out, &files).bottom() < DEFAULT[1] as f32 - 8.);
    assert_eq!(label(&out, control), at);
}

#[test]
fn dismiss_shows_beside_the_start_of_a_very_long_error() {
    let mut app = fixture(SettingsPage::Audio, "Studio");
    app.shared.set_error("Model download failed. ".repeat(100));
    let (_, out) = frame(&mut app, MIN, SessionPhase::Idle);
    assert!(label(&out, "Dismiss").bottom() < MIN[1] as f32 - 8.);
}

#[test]
fn dismiss_behaves_like_every_settings_button() {
    let mut app = fixture(SettingsPage::Dictation, "Studio");
    app.shared.set_error("Check microphone access.");
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let dismiss = label(&out, "Dismiss").center();
    input(&mut app, &ctx, vec![egui::Event::PointerMoved(dismiss)]);
    let out = input(&mut app, &ctx, vec![]);
    assert_eq!(
        out.platform_output.cursor_icon,
        egui::CursorIcon::PointingHand
    );
    click(&mut app, &ctx, dismiss);
    assert!(lock(&app.shared.error).is_none());
}

#[test]
fn viewing_output_preserves_literal_commas_and_does_not_save() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = fixture(SettingsPage::Output, "Studio");
    let path = dir.path().join("config.json");
    Arc::get_mut(&mut app.shared).unwrap().config_path = path.clone();
    lock(&app.shared.config).vocabulary = vec!["Acme, Inc.".into()];
    frame(&mut app, DEFAULT, SessionPhase::Idle);
    app.navigate(SettingsPage::Dictation);
    assert_eq!(lock(&app.shared.config).vocabulary, ["Acme, Inc."]);
    assert!(!path.exists());
}

#[test]
fn output_vocabulary_keeps_outside_changes_and_drops_removed_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = fixture(SettingsPage::Output, "Studio");
    let path = dir.path().join("config.json");
    Arc::get_mut(&mut app.shared).unwrap().config_path = path.clone();
    // An unedited Output page must not overwrite a `mumblctl vocabulary add`.
    frame(&mut app, DEFAULT, SessionPhase::Idle);
    app.shared
        .update_config(|c| {
            c.add_vocabulary("Kubernetes", &[]);
        })
        .unwrap();
    frame(&mut app, DEFAULT, SessionPhase::Idle);
    app.navigate(SettingsPage::Dictation);
    assert_eq!(lock(&app.shared.config).vocabulary, ["Kubernetes"]);

    // Removing a term in Settings drops its spellings; recasing keeps them.
    app.shared
        .update_config(|c| {
            c.add_vocabulary("NeMo", &["nemo".into()]);
            c.add_vocabulary("Vim", &["vem".into()]);
        })
        .unwrap();
    app.vocabulary_draft = Some("Kubernetes\nVIM".into());
    app.close_settings();
    let persisted: UserConfig = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(persisted.vocabulary, ["Kubernetes", "VIM"]);
    assert_eq!(persisted.vocabulary_sounds_like.len(), 1);
    assert_eq!(persisted.vocabulary_sounds_like["VIM"], ["vem"]);
}

#[test]
fn diagnostics_reports_failed_startup_and_missing_capture_helper() {
    let mut app = fixture(SettingsPage::Diagnostics, "Studio");
    app.shared.model_load_failed.store(true, Ordering::SeqCst);
    app.settings_cache
        .fixture_report()
        .commands
        .retain(|c| c.name != "parec");
    let (_, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    label(&out, "Model unavailable");
    label(&out, "Could not load parakeet-unified-en-0.6b");
    label(&out, "The parec recording command is missing");
    assert!(!labels(&out).any(|(s, _)| s.contains("via parec")));
}

#[test]
fn english_only_profiles_preserve_the_multilingual_preference() {
    let mut app = whisper_fixture(SettingsPage::Dictation, "Studio");
    let original = lock(&app.shared.config).model.clone();
    lock(&app.shared.config).language = Some("fr".into());
    for model in ["tiny.en", mumbl_asr::PARAKEET_MODEL] {
        lock(&app.shared.config).model = model.into();
        let (_, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
        label(&out, "English");
        label(&out, "For other languages, choose Whisper Turbo Q5.");
    }
    lock(&app.shared.config).model = original;
    let (_, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    label(&out, "French");
}

#[test]
fn disconnected_input_keeps_the_selected_id_and_shows_the_model() {
    let mut app = fixture(SettingsPage::Dictation, "Studio");
    app.settings_cache.fixture_report().audio_sources.clear();
    lock(&app.shared.config).microphone = Some("usb-unplugged".into());
    let (_, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    label(&out, "usb-unplugged is unavailable");
    label(&out, "Parakeet Unified");
    assert_eq!(
        lock(&app.shared.config).microphone.as_deref(),
        Some("usb-unplugged")
    );
}

#[test]
fn arrow_keys_stay_in_the_picker_and_end_reaches_the_last_language() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = whisper_fixture(SettingsPage::Dictation, "Studio 1");
    Arc::get_mut(&mut app.shared).unwrap().config_path = dir.path().join("config.json");
    app.settings_cache
        .fixture_report()
        .audio_sources
        .push(mumbl_platform::AudioSource {
            name: "usb".into(),
            id: "2".into(),
            description: "Studio 2".into(),
            monitor: false,
            unusable: false,
        });
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    click(&mut app, &ctx, label(&out, "System default").center());
    for _ in 0..3 {
        key(&mut app, &ctx, egui::Key::ArrowDown);
    }
    let selected = key(&mut app, &ctx, egui::Key::Enter);
    assert_eq!(app.settings_page, SettingsPage::Dictation);
    assert_eq!(lock(&app.shared.config).microphone.as_deref(), Some("usb"));
    click(&mut app, &ctx, label(&selected, "Automatic").center());
    key(&mut app, &ctx, egui::Key::End);
    key(&mut app, &ctx, egui::Key::Enter);
    assert_eq!(
        lock(&app.shared.config).language.as_deref(),
        Some(mumbl_asr::LANGUAGES.last().unwrap().0)
    );
}

#[test]
fn ollama_model_picker_filters_discovered_models_and_supports_manual_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut app = fixture(SettingsPage::Transforms, "Studio");
    Arc::get_mut(&mut app.shared).unwrap().config_path = path.clone();
    app.settings_cache
        .seed_ollama(crate::transforms::OllamaDiscovery::Available(vec![
            crate::transforms::LocalOllamaModel {
                name: "llama3.2:latest".into(),
                size_bytes: Some(2_000_000_000),
            },
            crate::transforms::LocalOllamaModel {
                name: "qwen2.5:7b".into(),
                size_bytes: Some(4_700_000_000),
            },
        ]));

    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    label(&out, "2 local models available on 127.0.0.1:11434.");
    let opened = click(&mut app, &ctx, label(&out, "Choose model").center());
    label(&opened, "qwen2.5:7b  ·  4.7 GB");
    label(&opened, "llama3.2:latest  ·  2.0 GB");

    // Filtering hides non-matching entries and clicking selects the match.
    let filtered = input(&mut app, &ctx, vec![egui::Event::Text("qwen".into())]);
    label(&filtered, "qwen2.5:7b  ·  4.7 GB");
    assert!(!labels(&filtered).any(|(s, _)| s.contains("llama3.2")));
    click(
        &mut app,
        &ctx,
        label(&filtered, "qwen2.5:7b  ·  4.7 GB").center(),
    );
    assert_eq!(lock(&app.shared.config).transforms.model, "qwen2.5:7b");

    // Typing an unlisted name offers a manual fallback.
    let after = input(&mut app, &ctx, vec![]);
    click(&mut app, &ctx, label(&after, "qwen2.5:7b").center());
    let custom = input(&mut app, &ctx, vec![egui::Event::Text("mistral:7b".into())]);
    click(
        &mut app,
        &ctx,
        label(&custom, "Use \"mistral:7b\"").center(),
    );
    assert_eq!(lock(&app.shared.config).transforms.model, "mistral:7b");

    // Configurable timeout picker saves the chosen timeout.
    let after_model = input(&mut app, &ctx, vec![]);
    let timeouts = click(&mut app, &ctx, label(&after_model, "90 s").center());
    click(&mut app, &ctx, label(&timeouts, "30 s").center());
    assert_eq!(lock(&app.shared.config).transforms.timeout_secs, 30);
    let saved: UserConfig = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved.transforms.model, "mistral:7b");
    assert_eq!(saved.transforms.timeout_secs, 30);
}

#[test]
fn history_diff_expands_side_by_side_and_copy_rewritten_never_mutates_history() {
    let mut app = fixture(SettingsPage::History, "Studio");
    populate(&app, 2);
    let before_entries = lock(&app.shared.history).clone();
    let before_rev = app.shared.history_revision.load(Ordering::SeqCst);

    // Wide/default window shows Raw and Final side by side.
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let expanded = click(&mut app, &ctx, label(&out, "Compare raw & final").center());
    let raw_head = label(&expanded, "Raw");
    let final_head = label(&expanded, "Final");
    assert!(raw_head.right() < final_head.left());
    assert!((raw_head.top() - final_head.top()).abs() < 2.0);
    for (text, r) in labels(&expanded) {
        assert!(
            r.right() <= DEFAULT[0] as f32 + 0.5 && r.left() >= 0.,
            "History diff overflow {text:?}: {r:?}"
        );
    }

    // Narrow width stacks Raw above Final without overflow.
    let narrow_size = [MIN[0], 640];
    let mut narrow = draw(&mut app, &ctx, narrow_size, SessionPhase::Idle, vec![]);
    narrow.textures_delta.clear();
    let raw_narrow = label(&narrow, "Raw");
    let final_narrow = label(&narrow, "Final");
    assert!(raw_narrow.bottom() < final_narrow.top());
    for (text, r) in labels(&narrow) {
        assert!(
            r.right() <= narrow_size[0] as f32 + 0.5 && r.left() >= 0.,
            "Narrow History diff overflow {text:?}: {r:?}"
        );
    }

    // Rewriting an entry by style produces styled output without mutating History.
    let mut config = lock(&app.shared.config).clone();
    config.replacements.push(mumbl_core::Replacement {
        from: "microphone".into(),
        to: "mic".into(),
        whole_word: true,
    });
    let entry = before_entries.last().unwrap();
    let chat = history::rewrite_history_by_style(entry, &config, mumbl_core::AppStyle::Chat);
    assert!(chat.contains("mic"), "{chat}");
    assert!(!chat.ends_with('.'), "{chat}");
    let raw_style = history::rewrite_history_by_style(entry, &config, mumbl_core::AppStyle::Raw);
    assert!(raw_style.starts_with("the "), "{raw_style}");
    assert_eq!(*lock(&app.shared.history), before_entries);
    assert_eq!(
        app.shared.history_revision.load(Ordering::SeqCst),
        before_rev
    );

    // A stale History rewrite that completes after epoch changes is discarded without copying.
    let (tx, rx) = std::sync::mpsc::channel();
    let stale_epoch = app.settings_cache.history_epoch;
    app.history_rewrite_job = Some(crate::transforms::HistoryRewriteJob {
        at: entry.at,
        epoch: stale_epoch,
        clear_epoch: app.shared.history_clear_epoch.load(Ordering::SeqCst),
        receiver: rx,
        cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    app.settings_cache.history_epoch += 1;
    tx.send(Ok("stale secret".into())).unwrap();
    app.poll_history_rewrite(&ctx);
    assert!(app.history_rewrite_job.is_none());
    assert!(app.settings_cache.pending_copy.is_none());
    assert!(app.settings_cache.last_copy.is_none());

    // So is one whose transcript was deleted or expired while it ran.
    let (tx, rx) = std::sync::mpsc::channel();
    app.history_rewrite_job = Some(crate::transforms::HistoryRewriteJob {
        at: entry.at,
        epoch: app.settings_cache.history_epoch,
        clear_epoch: app.shared.history_clear_epoch.load(Ordering::SeqCst),
        receiver: rx,
        cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    app.shared
        .history_clear_epoch
        .fetch_add(1, Ordering::SeqCst);
    tx.send(Ok("expired secret".into())).unwrap();
    app.poll_history_rewrite(&ctx);
    for _ in 0..50 {
        app.poll_copy(&ctx);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.settings_cache.last_copy.is_none());
}

#[test]
fn clipboard_splice_revokes_on_unwritable_config_and_signature_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut app = fixture(SettingsPage::Output, "Studio");
    Arc::get_mut(&mut app.shared).unwrap().config_path = path.clone();

    app.shared
        .update_config(|c| {
            c.text_cleanup.spoken_clipboard_splice = true;
            c.dictation_signature = "— Dictated".into();
        })
        .unwrap();
    let saved: UserConfig = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(saved.text_cleanup.spoken_clipboard_splice);
    assert_eq!(saved.dictation_signature, "— Dictated");

    // Revoking spoken_clipboard_splice still takes effect in memory if saving fails.
    Arc::get_mut(&mut app.shared).unwrap().config_path = dir.path().to_owned();
    assert!(
        app.shared
            .update_config(|c| c.text_cleanup.spoken_clipboard_splice = false)
            .is_err()
    );
    assert!(
        !lock(&app.shared.config)
            .text_cleanup
            .spoken_clipboard_splice
    );
}

#[test]
fn a_competing_native_cut_preserves_the_editor_and_clipboard() {
    let mut app = fixture(SettingsPage::History, "Studio");
    populate(&app, 3);
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    click(&mut app, &ctx, label(&out, "Search transcripts").center());
    input(&mut app, &ctx, vec![egui::Event::Text("Notes".into())]);
    let shared = app.shared.clone();
    let _delivery = shared.begin_delivery();
    let output = input(&mut app, &ctx, vec![egui::Event::Copy, egui::Event::Cut]);
    assert_eq!(app.history_query, "Notes");
    assert!(
        !output
            .platform_output
            .commands
            .iter()
            .any(|c| matches!(c, egui::OutputCommand::CopyText(_)))
    );
    assert!(
        lock(&shared.error)
            .as_deref()
            .unwrap()
            .contains("delivering")
    );
}

#[test]
fn a_keyboard_unavailable_wayland_session_keeps_manual_recovery_visible() {
    let mut app = fixture(SettingsPage::Dictation, "Studio");
    app.shared.push_to_talk_ready.store(false, Ordering::SeqCst);
    let desktop = app.settings_cache.fixture_report();
    desktop.session_type = "wayland".into();
    desktop.automatic_delivery = None;
    let (_, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    label(&out, "Hold the dash");
    assert!(!labels(&out).any(|(s, _)| matches!(s, "Delivery" | "Paste automatically")));
    label(
        &out,
        "Automatic paste is unavailable here. Copy your text from History.",
    );
    app.navigate(SettingsPage::Diagnostics);
    let (_, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    label(&out, "Manual copy only");
    label(&out, "Install wl-copy and wtype, or copy from History.");
    label(&out, "Open History");
    label(&out, "Keyboard unavailable");
}

const WINDOW: [u32; 2] = [1280, 800];

/// An onboarding that never opens the microphone or starts a download.
fn onboarding(app: &mut MumblApp) -> &mut Onboarding {
    let mut ob = Onboarding::new();
    ob.listen = false;
    // Snapshots use a fixed clock: 5:52 pm.
    ob.clock_start = 17. * 60. + 52.;
    app.settings_cache.onboarding.insert(ob)
}

fn take(app: &MumblApp, text: &str) {
    lock(&app.shared.history).push(crate::history::HistoryEntry {
        at: 1_735_732_800_000,
        text: text.into(),
        raw: String::new(),
        app: None,
        model: None,
        audio: None,
        raw_take: false,
        memory_only: true,
    });
    app.shared.history_revision.fetch_add(1, Ordering::SeqCst);
}

fn score(secs: f32, wpm: f32, errors: usize) -> Option<Score> {
    Some(Score { secs, wpm, errors })
}

/// The onboarding settled on job `index`, the jobs before it done.
fn at_job(app: &mut MumblApp, index: usize) -> &mut Onboarding {
    let ob = onboarding(app);
    ob.act = Act::Job(index);
    ob.act_since = -5.;
    ob.started = -60.;
    for (done, job) in JOBS.iter().enumerate().take(index) {
        ob.scores[done] = score(11.2, 49., 2);
        ob.texts[done] = Some(job.line.into());
    }
    ob
}

fn replying(app: &mut MumblApp) {
    at_job(app, 1);
}

type Prepare = fn(&mut MumblApp);

fn onboarding_frames() -> [(&'static str, Prepare); 14] {
    [
        ("Onboarding wake", |app| {
            app.settings_cache
                .fixture_models()
                .sizes
                .insert(mumbl_asr::DEFAULT_MODEL.into(), None);
            // A pending target keeps the onboarding from starting a real download.
            app.settings_cache.target = Some(mumbl_asr::DEFAULT_MODEL);
            onboarding(app);
        }),
        ("Onboarding heard", |app| {
            let ob = onboarding(app);
            ob.heard = 2.;
            ob.heard_at = Some(-0.3);
            ob.morph = 1.;
        }),
        ("Onboarding commit", |app| {
            let ob = at_job(app, 0);
            ob.typed = "Fix the crash whne the mic".into();
            ob.typing_started = Some(-4.);
        }),
        ("Onboarding reply", replying),
        ("Onboarding committed", |app| {
            let ob = at_job(app, 0);
            ob.typed = JOBS[0].line.into();
            ob.texts[0] = Some(JOBS[0].line.into());
            ob.scores[0] = score(11.2, 49., 0);
            ob.done_at = Some(-0.6);
        }),
        // Half a second into submitting: the check is drawing.
        ("Onboarding replied", |app| {
            let ob = at_job(app, 1);
            ob.take = Some((JOBS[1].line.into(), -3.));
            ob.texts[1] = Some(JOBS[1].line.into());
            ob.scores[1] = score(3.1, 168., 0);
            ob.done_at = Some(0.);
        }),
        ("Onboarding missed", |app| {
            let ob = at_job(app, 2);
            ob.take = Some((
                "The crash fix is merged and the build is grain. See you tomorrow.".into(),
                -5.,
            ));
        }),
        ("Onboarding mail", |app| {
            at_job(app, 2);
        }),
        // The page drags a selection across its draft.
        ("Onboarding polish selecting", |app| {
            let ob = at_job(app, 3);
            ob.act = Act::Polish;
            ob.act_since = -0.65;
        }),
        // The draft selected, waiting for the shortcut.
        ("Onboarding polish", |app| {
            let ob = at_job(app, 3);
            ob.act = Act::Polish;
            ob.act_since = -10.;
        }),
        // Without a model, the example's fillers fade while the sentence
        // closes up.
        ("Onboarding polishing", |app| {
            let ob = at_job(app, 3);
            ob.act = Act::Polish;
            ob.act_since = -10.;
            ob.polished = Some((SMOOTH.into(), -0.15));
        }),
        ("Onboarding polished", |app| {
            let ob = at_job(app, 3);
            ob.act = Act::Polish;
            ob.act_since = -10.;
            ob.polished = Some((SMOOTH.into(), -10.));
        }),
        // Your own words, back from the local model.
        // What a local model made of the draft.
        ("Onboarding polished by a model", |app| {
            let ob = at_job(app, 3);
            ob.act = Act::Polish;
            ob.act_since = -10.;
            ob.polished = Some((
                "I think we should merge the crash fix tonight and let the team know.".into(),
                -10.,
            ));
        }),
        ("Onboarding done", |app| {
            let ob = at_job(app, 3);
            ob.act = Act::Done;
            ob.act_since = -10.;
            ob.started = -130.;
            ob.scores = [
                score(11.2, 49., 2),
                score(3.1, 168., 0),
                score(2.8, 176., 0),
            ];
        }),
    ]
}

#[test]
fn onboarding_clears_the_desk() {
    let mut app = fixture(SettingsPage::Setup, "Studio microphone");
    onboarding(&mut app);
    let ctx = egui::Context::default();
    crate::fonts::install(&ctx);
    let step = |app: &mut MumblApp, events| {
        let mut out = draw(app, &ctx, WINDOW, SessionPhase::Idle, events);
        out.textures_delta.clear();
        out
    };
    let ob = |app: &MumblApp| app.settings_cache.onboarding.as_ref().unwrap().act;
    // Text arrives over a couple of frames.
    for _ in 0..3 {
        step(&mut app, vec![]);
    }
    let out = step(&mut app, vec![]);
    label(&out, "Three things left before you head out.");
    // No sidebar during the onboarding.
    assert!(!labels(&out).any(|(s, _)| s == "Diagnostics"));
    app.settings_cache.onboarding.as_mut().unwrap().act = Act::Job(0);
    step(&mut app, vec![]);
    step(&mut app, vec![egui::Event::Text(JOBS[0].line.into())]);
    let typed = app.settings_cache.onboarding.as_ref().unwrap().scores[0];
    assert_eq!(typed.unwrap().errors, 0);
    // The finished job holds a beat, then the next window comes forward.
    for _ in 0..5 {
        step(&mut app, vec![]);
    }
    assert_eq!(ob(&app), Act::Job(1));
    take(&app, JOBS[1].line);
    for _ in 0..14 {
        step(&mut app, vec![]);
    }
    assert_eq!(ob(&app), Act::Job(2));
    // A misheard word waits to be taught.
    step(&mut app, vec![]);
    take(
        &app,
        "The crash fix is merged and the build is grain. See you tomorrow.",
    );
    for _ in 0..12 {
        step(&mut app, vec![]);
    }
    let out = step(&mut app, vec![]);
    assert_eq!(ob(&app), Act::Job(2));
    let teach = label(&out, "Teach \u{201c}green\u{201d}").center();
    for pressed in [true, false] {
        step(&mut app, pointer(teach, pressed));
    }
    // The fixture cannot save settings, so check what the onboarding taught.
    let added = &app.settings_cache.onboarding.as_ref().unwrap().added;
    assert_eq!(added, &["green"]);
    let out = step(&mut app, vec![]);
    label(&out, "Next");
    // Practice dictation skips local transforms while the onboarding is open.
    assert!(app.shared.onboarding_active.load(Ordering::SeqCst));
    // Enter accepts the take, as Next does.
    step(&mut app, enter());
    for _ in 0..8 {
        step(&mut app, vec![]);
    }
    assert_eq!(ob(&app), Act::Done);
    step(&mut app, enter());
    assert_eq!(ob(&app), Act::Polish);
    // The page selects its draft, then asks for the transform shortcut.
    for _ in 0..7 {
        step(&mut app, vec![]);
    }
    let out = step(&mut app, vec![]);
    label(&out, "to polish the selection");
    // The shortcut reaches the onboarding instead of a real selection; with
    // no local model, it polishes the example.
    app.shared
        .onboarding_transform
        .store(true, Ordering::SeqCst);
    step(&mut app, vec![]);
    let out = step(&mut app, vec![]);
    assert!(
        app.settings_cache
            .onboarding
            .as_ref()
            .unwrap()
            .polished
            .is_some()
    );
    label(&out, "Start dictating");
    step(&mut app, enter());
    assert!(app.settings_cache.onboarding.is_none());
    assert!(!app.shared.onboarding_active.load(Ordering::SeqCst));
}

fn enter() -> Vec<egui::Event> {
    [true, false]
        .map(|pressed| egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        })
        .to_vec()
}

#[test]
fn try_box_previews_cleanup_and_replacements_without_saving() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = fixture(SettingsPage::Output, "Studio");
    let path = dir.path().join("config.json");
    Arc::get_mut(&mut app.shared).unwrap().config_path = path.clone();
    lock(&app.shared.config)
        .replacements
        .push(mumbl_core::Replacement {
            from: "mumble".into(),
            to: "Mumbl".into(),
            whole_word: true,
        });
    let tall = [780, 2400];
    let (ctx, out) = frame(&mut app, tall, SessionPhase::Idle);
    let step = |app: &mut MumblApp, events| {
        let mut out = draw(app, &ctx, tall, SessionPhase::Idle, events);
        out.textures_delta.clear();
        out
    };
    let field = label(&out, "Sample sentence").center();
    for pressed in [true, false] {
        step(&mut app, pointer(field, pressed));
    }
    step(
        &mut app,
        vec![egui::Event::Text("um I use mumble daily".into())],
    );
    let out = step(&mut app, vec![]);
    label(&out, "I use Mumbl daily.");
    // A trailing spoken line break is named, since it is invisible otherwise.
    step(&mut app, vec![egui::Event::Text(" new line".into())]);
    let out = step(&mut app, vec![]);
    label(&out, "I use Mumbl daily.");
    label(&out, "Then a line break.");
    assert!(lock(&app.shared.history).is_empty());
    assert!(!path.exists());
    assert_eq!(lock(&app.shared.config).replacements.len(), 1);
}

#[test]
fn cleanup_preview_follows_the_app_style() {
    let config = UserConfig::default();
    let say = "hello there";
    assert_eq!(
        output::cleanup_preview(&config, mumbl_core::AppStyle::Prose, say),
        "Hello there."
    );
    assert_eq!(
        output::cleanup_preview(&config, mumbl_core::AppStyle::Chat, say),
        "Hello there"
    );
    assert_eq!(
        output::cleanup_preview(&config, mumbl_core::AppStyle::Raw, say),
        "hello there"
    );
    assert_eq!(
        output::cleanup_preview(&config, mumbl_core::AppStyle::Prose, "um uh"),
        ""
    );
}

#[test]
fn more_menu_deletes_only_that_transcript() {
    let mut app = fixture(SettingsPage::History, "Studio");
    populate(&app, 2);
    let (ctx, out) = frame(&mut app, DEFAULT, SessionPhase::Idle);
    let meta = labels(&out)
        .find(|(s, _)| s.ends_with("·  Notes"))
        .unwrap()
        .1;
    // Tab order in a row is Copy, Copy rewritten, then More actions.
    let more = (0..30)
        .filter_map(|_| {
            key(&mut app, &ctx, egui::Key::Tab);
            let focused = ctx.read_response(ctx.memory(|m| m.focused())?)?;
            (focused.rect.right() > meta.right()
                && focused.rect.y_range().contains(meta.center().y))
            .then_some(focused)
        })
        .nth(2)
        .expect("the first transcript's More icon should be reachable by Tab");
    let menu = click(&mut app, &ctx, more.rect.center());
    let deleted = lock(&app.shared.history).last().unwrap().at;
    click(&mut app, &ctx, label(&menu, "Delete transcript").center());
    let remaining = lock(&app.shared.history).clone();
    assert_eq!(remaining.len(), 1);
    assert_ne!(remaining[0].at, deleted);
}

#[test]
fn vocabulary_csv_buttons_export_and_import_through_a_file() {
    use super::output::{CsvAction, transfer_csv};
    let dir = tempfile::tempdir().unwrap();
    let source = Shared::from_files(dir.path().join("a.json"), dir.path().join("a.jsonl"), None);
    source
        .update_config(|c| {
            c.add_vocabulary("NeMo", &["knee mo".into()]);
            c.add_vocabulary("Mumbl", &[]);
        })
        .unwrap();
    let file = dir.path().join("vocabulary.csv");
    let exported = transfer_csv(&source, CsvAction::Export, &file).unwrap();
    assert_eq!(exported, format!("Exported to {}.", file.display()));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "NeMo,knee mo\nMumbl\n"
    );

    let target = Shared::from_files(dir.path().join("b.json"), dir.path().join("b.jsonl"), None);
    target
        .update_config(|c| {
            c.add_vocabulary("nemo", &["neemo".into()]);
        })
        .unwrap();
    let imported = transfer_csv(&target, CsvAction::Import, &file).unwrap();
    assert_eq!(imported, "Imported 2 rows: 1 new terms.");
    let entries = lock(&target.config).vocabulary_entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].sounds_like, ["neemo", "knee mo"]);
    let missing = transfer_csv(&target, CsvAction::Import, &dir.path().join("none.csv"));
    assert!(format!("{:#}", missing.unwrap_err()).contains("Could not read"));
    // Export replaces an older backup whole, and a failed write leaves no file.
    std::fs::write(&file, "old backup").unwrap();
    transfer_csv(&target, CsvAction::Export, &file).unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "nemo,neemo,knee mo\nMumbl\n"
    );
    let link = dir.path().join("link.csv");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    transfer_csv(&source, CsvAction::Export, &link).unwrap();
    assert!(link.is_symlink());
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "NeMo,knee mo\nMumbl\n"
    );
    let pipe = std::ffi::CString::new(
        dir.path()
            .join("pipe.csv")
            .into_os_string()
            .into_encoded_bytes(),
    )
    .unwrap();
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    let blocked = transfer_csv(&target, CsvAction::Import, &dir.path().join("pipe.csv"));
    assert!(format!("{:#}", blocked.unwrap_err()).contains("not a regular file"));
    let nowhere = dir.path().join("missing/vocabulary.csv");
    assert!(transfer_csv(&target, CsvAction::Export, &nowhere).is_err());
    assert!(!nowhere.exists());

    // Tall enough to show the Vocabulary card without scrolling.
    const TALL: [u32; 2] = [900, 1600];
    let mut app = fixture(SettingsPage::Output, "Studio");
    let (_, out) = frame(&mut app, TALL, SessionPhase::Idle);
    label(&out, "Import CSV…");
    label(&out, "Export CSV…");
    app.settings_cache.vocabulary_file_done = Some("Exported to /tmp/v.csv.".into());
    let (_, out) = frame(&mut app, TALL, SessionPhase::Idle);
    label(&out, "Exported to /tmp/v.csv.");

    // While a chooser is open, the editor is locked so an edit can't undo the import.
    let (tx, rx) = std::sync::mpsc::channel();
    app.settings_cache.vocabulary_file = Some(rx);
    let (ctx, _) = frame(&mut app, TALL, SessionPhase::Idle);
    let editor = egui::Id::new("settings-vocabulary");
    assert!(!ctx.read_response(editor).unwrap().enabled());
    // A finished chooser that sent nothing unlocks it, and closing clears the message.
    drop(tx);
    let (ctx, _) = frame(&mut app, TALL, SessionPhase::Idle);
    assert!(app.settings_cache.vocabulary_file.is_none());
    assert!(ctx.read_response(editor).unwrap().enabled());
    app.close_settings();
    assert!(app.settings_cache.vocabulary_file_done.is_none());
}

/// Open the newest History entry's More menu by keyboard: Copy, Rewrite, then
/// More. The output keeps every frame's textures so it can be painted.
fn open_more_menu(app: &mut MumblApp) -> (egui::Context, egui::FullOutput) {
    let (ctx, mut out) = render_frame(app, DEFAULT, SessionPhase::Idle);
    ctx.memory_mut(|m| m.request_focus(egui::Id::new("settings-history-search")));
    let focused = |ctx: &egui::Context| {
        ctx.read_response(ctx.memory(|m| m.focused()).unwrap())
            .unwrap()
            .rect
    };
    let tab = |pressed| egui::Event::Key {
        key: egui::Key::Tab,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    for i in 0..3 {
        for events in [vec![tab(true), tab(false)], vec![]] {
            out.append(draw(app, &ctx, DEFAULT, SessionPhase::Idle, events));
        }
        if i == 0 {
            assert_eq!(focused(&ctx).size(), egui::Vec2::splat(ICON_BUTTON_SIZE));
        }
    }
    let more = focused(&ctx).center();
    for events in [pointer(more, true), pointer(more, false), vec![]] {
        out.append(draw(app, &ctx, DEFAULT, SessionPhase::Idle, events));
    }
    (ctx, out)
}

#[test]
fn history_menu_offers_the_recording_only_while_it_exists() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("snippet-1.wav");
    std::fs::write(&wav, b"RIFF").unwrap();
    for present in [true, false] {
        let mut app = fixture(SettingsPage::History, "Studio");
        app.settings_cache.fixture_desktop().snippets = dir.path().into();
        populate(&app, 1);
        lock(&app.shared.history)[0].audio = Some("snippet-1.wav".into());
        let (_, mut out) = open_more_menu(&mut app);
        out.textures_delta.clear();
        if present {
            label(&out, "Play recording");
            label(&out, "Copy recording path");
            label(&out, "Delete transcript and recording");
            std::fs::remove_file(&wav).unwrap();
        } else {
            label(&out, "Delete transcript");
            assert!(!labels(&out).any(|(s, _)| s == "Play recording"));
        }
    }
}

#[test]
fn a_recorded_shortcut_replaces_the_old_one_and_escape_or_a_clash_keeps_it() {
    use crate::input::{Down, Shortcuts};
    use mumbl_core::hotkey::{ALT, CTRL, SHIFT};
    let dir = tempfile::tempdir().unwrap();
    let mut app = fixture(SettingsPage::Dictation, "Studio");
    let path = dir.path().join("config.json");
    Arc::get_mut(&mut app.shared).unwrap().config_path = path.clone();
    let mut shortcuts = Shortcuts::new(app.shared.clone());
    let ctx = egui::Context::default();
    crate::fonts::install(&ctx);
    let settled = |app: &mut MumblApp, ctx: &egui::Context| {
        for _ in 0..2 {
            draw(app, ctx, [780, 1100], SessionPhase::Idle, vec![])
                .textures_delta
                .clear();
        }
        let mut out = draw(app, ctx, [780, 1100], SessionPhase::Idle, vec![]);
        out.textures_delta.clear();
        out
    };
    let click = |app: &mut MumblApp, pos| {
        for pressed in [true, false] {
            let event = egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let events = vec![egui::Event::PointerMoved(pos), event];
            draw(app, &ctx, [780, 1100], SessionPhase::Idle, events)
                .textures_delta
                .clear();
        }
        settled(app, &ctx)
    };
    let missing = |out: &egui::FullOutput, text| !labels(out).any(|(s, _)| s == text);
    // Opens the recorder from the row called `title`, then presses the keys
    // and lets them go.
    let mut record = |app: &mut MumblApp, title: &str, modifiers: u8, keys: &[u16]| {
        let out = settled(app, &ctx);
        let row = label(&out, title).center().y;
        let (_, button) = labels(&out)
            .filter(|(s, _)| ["Ctrl + Super", "Not set", "F9"].contains(s))
            .min_by_key(|(_, rect)| (rect.center().y - row).abs() as i32)
            .unwrap();
        let out = click(app, button.center());
        label(&out, "Press keys…");
        let keys = keys.iter().copied().collect();
        shortcuts.update(Down { modifiers, keys });
        // The page ignores the keys while the recorder shows them.
        let tab = egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        draw(app, &ctx, [780, 1100], SessionPhase::Idle, vec![tab])
            .textures_delta
            .clear();
        let held = settled(app, &ctx);
        shortcuts.update(Down::default());
        (held, settled(app, &ctx))
    };
    let saved =
        || -> UserConfig { serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap() };

    // Each key shows as it goes down, and letting go saves them.
    let (held, out) = record(&mut app, "Hold to dictate", CTRL | ALT, &[36]);
    label(&held, "Ctrl + Alt + J");
    label(&held, "Let go to save.");
    label(&out, "Saved.");
    label(&out, "Ctrl + Alt + J");
    assert_eq!(saved().dictation_hotkey.to_string(), "Ctrl+Alt+J");
    let (_, out) = record(&mut app, "Raw dictation", 0, &[67]);
    label(&out, "F9");
    app.settings_cache.hotkey_saved = None;
    label(&settled(&mut app, &ctx), "Clear");
    assert_eq!(saved().raw_dictation_hotkey.unwrap().to_string(), "F9");

    // Escape keeps it.
    let (_, out) = record(&mut app, "Raw dictation", 0, &[1]);
    label(&out, "F9");
    // Clashes and typing keys say why and wait for other keys.
    for (modifiers, keys, why) in [
        (
            CTRL | SHIFT,
            &[][..],
            "Part of Ctrl + Shift + V, used for pasting.",
        ),
        (CTRL, &[47], "Already used for pasting."),
        (CTRL, &[44], "Apps use this. Add Super or Ctrl + Alt."),
        (0, &[32], "D needs Super or Ctrl + Alt with it."),
        (0, &[240], "Mumbl can't use that key in a shortcut."),
        (CTRL, &[], "Add a second key."),
    ] {
        let (held, out) = record(&mut app, "Raw dictation", modifiers, keys);
        // Modifiers may be the start of a longer shortcut.
        assert_eq!(missing(&held, why), keys.is_empty(), "{why}");
        // Messages come and go without moving the next row.
        let next = |out| label(out, "Cancel recording");
        assert_eq!(next(&held), next(&out));
        label(&out, why);
        // Clicking the value, or anywhere else, keeps the old one.
        let shown = mumbl_core::hotkey::names(modifiers, keys.first().copied());
        let value = label(&out, &shown.collect::<Vec<_>>().join(" + ")).center();
        let elsewhere = label(&out, "Microphone").center();
        let out = click(&mut app, if keys.is_empty() { elsewhere } else { value });
        label(&out, "F9");
    }
    assert_eq!(saved().raw_dictation_hotkey.unwrap().to_string(), "F9");

    // Reset explains itself when the default is taken by now.
    lock(&app.shared.config).raw_dictation_hotkey = Some(mumbl_core::Hotkey::default());
    let out = settled(&mut app, &ctx);
    let out = click(&mut app, label(&out, "Reset").center());
    label(&out, "Already used for raw dictation.");
    // None of it started a take.
    assert_eq!(lock(&app.shared.machine).phase(), SessionPhase::Idle);
    assert!(lock(&app.shared.error).is_none());
}

#[test]
fn keys_pressed_after_leaving_the_recorder_are_never_saved() {
    use crate::input::{Down, HotkeyCapture, HotkeySlot, Shortcuts};
    let mut app = fixture(SettingsPage::Dictation, "Studio");
    let mut shortcuts = Shortcuts::new(app.shared.clone());
    let alt_f4 = Down {
        modifiers: mumbl_core::hotkey::ALT,
        keys: [62].into(),
    };
    let start = |app: &MumblApp| {
        *lock(&app.shared.hotkey_capture) = Some(HotkeyCapture::new(HotkeySlot::Dictation));
    };
    // Closed with Alt+F4: the window goes before the keys are let go.
    start(&app);
    shortcuts.update(alt_f4);
    app.close_settings();
    shortcuts.update(Down::default());
    assert!(lock(&app.shared.hotkey_capture).is_none());
    start(&app);
    app.navigate(SettingsPage::Audio);
    assert!(lock(&app.shared.hotkey_capture).is_none());
    app.navigate(SettingsPage::Dictation);
    let config = lock(&app.shared.config);
    assert_eq!(config.dictation_hotkey, mumbl_core::Hotkey::default());
}

#[test]
fn a_shortcut_the_desktop_uses_is_refused_and_flagged_if_already_saved() {
    use crate::input::{Down, HotkeyCapture, HotkeySlot, Shortcuts};
    let mut app = fixture(SettingsPage::Dictation, "Studio");
    let used = "Already used for switching windows.";
    let has = |app: &mut MumblApp, focused| {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        let events = vec![egui::Event::WindowFocused(focused)];
        let mut out = draw(app, &ctx, DEFAULT, SessionPhase::Idle, events);
        out.textures_delta.clear();
        labels(&out).any(|(s, _)| s == used)
    };
    assert!(!has(&mut app, true));
    let alt_tab = "Alt+Tab".parse().unwrap();
    for saved in [mumbl_core::Hotkey::default(), alt_tab] {
        lock(&app.shared.config).dictation_hotkey = saved;
        assert_eq!(has(&mut app, true), saved == alt_tab);
        *lock(&app.shared.hotkey_capture) = Some(HotkeyCapture::new(HotkeySlot::Dictation));
        assert!(!has(&mut app, true));
        let mut shortcuts = Shortcuts::new(app.shared.clone());
        shortcuts.update(Down {
            modifiers: mumbl_core::hotkey::ALT,
            keys: [15].into(),
        });
        // Another window comes to the front before the keys are let go.
        assert!(has(&mut app, false));
        shortcuts.update(Down::default());
        assert!(has(&mut app, false));
        assert!(has(&mut app, true));
        assert!(lock(&app.shared.hotkey_capture).is_some());
        assert_eq!(lock(&app.shared.config).dictation_hotkey, saved);
        app.stop_recording_hotkey();
    }
}
