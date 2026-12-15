//! First-run onboarding, drawn over the whole Settings window.
//!
//! Act one, Meet the dash: the overlay's own dash, four times larger, wakes
//! into the recording ribbon and follows your voice; that is the microphone
//! check. Act two, The race: type a line against the clock, then say it. The
//! reveal compares your own two speeds and turns words Mumbl missed into
//! vocabulary with one tap. The speech model downloads in the corner pill
//! from the first frame.

use super::*;
use crate::overlay::{LevelMeter, MumblApp};
use egui::{
    Align, Align2, Color32, FontId, Layout, Pos2, Rect, RichText, Stroke, Ui, UiBuilder, Vec2,
    emath::TSTransform, pos2, text::LayoutJob, vec2,
};

const SENTENCES: [&str; 4] = [
    "Ship the fix tonight and tell the team it works.",
    "Book a table for four at seven and bring the slides.",
    "Remind me to call the bank before lunch on Friday.",
    "The build is green, so merge it after the review.",
];
/// The hero draws the overlay's own dash and pill, this many times larger.
const HERO: f32 = 4.0;
/// Seconds of speech-level sound before act one counts you as heard.
const HEARD_SECS: f32 = 0.9;
/// Recorder loudness that counts as speech rather than room noise.
const SPEECH_LOUDNESS: f32 = 0.4;
/// Pause on "There you are." before the race starts by itself.
const HEARD_BEAT: f64 = 2.2;
/// Each spoken word lands this long after the previous one.
const WORD_STAGGER: f64 = 0.07;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Act {
    Dash,
    Type,
    Speak,
    Reveal,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Score {
    pub(super) secs: f32,
    pub(super) wpm: f32,
    pub(super) errors: usize,
}

/// A missed word on its way into the vocabulary row.
struct Flight {
    word: String,
    from: Pos2,
    since: f64,
}

pub(crate) struct Onboarding {
    pub(super) act: Act,
    /// When the current act began; NaN until the first frame sets it.
    pub(super) act_since: f64,
    /// Act one opens the microphone by itself. Tests turn this off.
    pub(super) listen: bool,
    microphone: Option<mumbl_audio::Recorder>,
    microphone_error: Option<String>,
    meter: LevelMeter,
    pub(super) morph: f32,
    /// Seconds of voice heard in act one.
    pub(super) heard: f32,
    pub(super) heard_at: Option<f64>,
    download_started: bool,
    last_time: Option<f64>,
    /// The typing caret glides to its next spot instead of jumping.
    caret: Option<Pos2>,
    pub(super) sentence: usize,
    pub(super) typed: String,
    pub(super) typing_started: Option<f64>,
    pub(super) typing: Option<Score>,
    recording_since: Option<f64>,
    spoken_secs: Option<f32>,
    /// History revision when act two's speaking round opened.
    pub(super) since: u64,
    /// The take and when it arrived.
    pub(super) spoken: Option<(String, f64)>,
    pub(super) speaking: Option<Score>,
    flights: Vec<Flight>,
    pub(super) added: Vec<String>,
}

impl Onboarding {
    pub(super) fn new(shared: &crate::session::Shared) -> Self {
        Self {
            act: Act::Dash,
            act_since: f64::NAN,
            listen: true,
            microphone: None,
            microphone_error: None,
            meter: LevelMeter::new(),
            morph: 0.,
            heard: 0.,
            heard_at: None,
            download_started: false,
            last_time: None,
            caret: None,
            sentence: 0,
            typed: String::new(),
            typing_started: None,
            typing: None,
            recording_since: None,
            spoken_secs: None,
            since: shared.history_revision.load(Ordering::SeqCst),
            spoken: None,
            speaking: None,
            flights: Vec::new(),
            added: Vec::new(),
        }
    }

    fn go(&mut self, act: Act, now: f64) {
        self.act = act;
        self.act_since = now;
        if act != Act::Dash {
            // The race needs the microphone for real dictation.
            self.microphone = None;
        }
    }

    fn target(&self) -> &'static str {
        SENTENCES[self.sentence % SENTENCES.len()]
    }

    fn restart_race(&mut self, now: f64) {
        self.sentence += 1;
        self.typed.clear();
        self.typing_started = None;
        self.typing = None;
        self.spoken = None;
        self.speaking = None;
        self.spoken_secs = None;
        self.recording_since = None;
        self.caret = None;
        self.go(Act::Type, now);
    }
}

/// Words per minute by the typing convention of five characters a word, so
/// typed and spoken speeds compare like for like.
pub(super) fn words_per_minute(characters: usize, secs: f32) -> f32 {
    characters as f32 / 5. / (secs.max(0.2) / 60.)
}

/// Characters of `typed` that differ from `target` at the same position.
pub(super) fn typos(target: &str, typed: &str) -> usize {
    typed
        .chars()
        .zip(target.chars())
        .filter(|(a, b)| a != b)
        .count()
}

/// Each word of `expected` paired with whether `heard` contains it, aligned by
/// a longest common subsequence of case- and punctuation-free words.
pub(super) fn compare_words(expected: &str, heard: &str) -> Vec<(String, bool)> {
    fn key(word: &str) -> String {
        word.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    }
    let expected: Vec<&str> = expected.split_whitespace().collect();
    let wanted: Vec<String> = expected.iter().map(|w| key(w)).collect();
    let heard: Vec<String> = heard.split_whitespace().map(key).collect();
    let (n, m) = (wanted.len(), heard.len());
    // lengths[i][j]: common words between wanted[i..] and heard[j..].
    let mut lengths = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lengths[i][j] = if wanted[i] == heard[j] {
                lengths[i + 1][j + 1] + 1
            } else {
                lengths[i + 1][j].max(lengths[i][j + 1])
            };
        }
    }
    let mut matched = vec![false; n];
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if wanted[i] == heard[j] {
            matched[i] = true;
            i += 1;
            j += 1;
        } else if lengths[i + 1][j] >= lengths[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    expected
        .iter()
        .zip(matched)
        // A bare dash or symbol has nothing to hear.
        .map(|(word, ok)| ((*word).to_owned(), ok || key(word).is_empty()))
        .collect()
}

/// A word as it belongs in the vocabulary, without surrounding punctuation.
fn term(word: &str) -> &str {
    word.trim_matches(|c: char| !c.is_alphanumeric())
}

/// "731 MB" or "1.5 GB" in bytes.
fn approximate_bytes(size: &str) -> Option<f32> {
    let mut parts = size.split_whitespace();
    let value: f32 = parts.next()?.parse().ok()?;
    match parts.next()? {
        "MB" => Some(value * 1e6),
        "GB" => Some(value * 1e9),
        _ => None,
    }
}

/// A strong ease-out, close to cubic-bezier(0.23, 1, 0.32, 1): quick to
/// respond, long to settle.
fn ease_out(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(5)
}

/// A strong ease-in-out, close to cubic-bezier(0.77, 0, 0.175, 1), for things
/// moving or growing while on screen.
fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    if t < 0.5 {
        16. * t.powi(5)
    } else {
        1. - (-2. * t + 2.).powi(5) / 2.
    }
}

/// Progress of an entrance that starts `delay` seconds into `age` and lasts
/// `secs`, eased.
fn enter(age: f32, delay: f32, secs: f32) -> f32 {
    ease_out((age - delay) / secs)
}

fn font(size: f32, bold: bool) -> FontId {
    let family = if bold {
        crate::fonts::semibold()
    } else {
        egui::FontFamily::Proportional
    };
    FontId::new(size, family)
}

fn text_at(painter: &egui::Painter, pos: Pos2, text: &str, size: f32, color: Color32, bold: bool) {
    painter.text(pos, Align2::CENTER_CENTER, text, font(size, bold), color);
}

/// Text laid out once at its final size, with display sizes tracked a touch
/// tighter, as Inter wants.
fn galley(
    ctx: &egui::Context,
    text: &str,
    size: f32,
    color: Color32,
    bold: bool,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat {
            font_id: font(size, bold),
            color,
            extra_letter_spacing: if size >= 28. { -size * 0.02 } else { 0. },
            ..Default::default()
        },
    );
    job.wrap.max_width = f32::INFINITY;
    ctx.fonts_mut(|f| f.layout_job(job))
}

/// Text that arrives: fades in, rises 10 points and settles from 96% scale as
/// `t` goes 0 to 1. It draws on its own transformed layer, so the motion is
/// sub-pixel smooth; plain text snaps to whole pixels and steps.
#[allow(clippy::too_many_arguments)]
fn arriving(
    ctx: &egui::Context,
    id: impl std::hash::Hash + std::fmt::Debug,
    at: Pos2,
    anchor: Align2,
    text: &str,
    size: f32,
    color: Color32,
    bold: bool,
    t: f32,
) {
    if t <= 0. {
        return;
    }
    let galley = galley(ctx, text, size, color, bold);
    let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::new(("onboarding-text", id)));
    let offset = vec2(0., (1. - t) * 10.);
    let scale = 0.96 + 0.04 * t;
    ctx.set_transform_layer(
        layer,
        TSTransform::new((at.round() + offset).to_vec2(), scale),
    );
    let mut painter = ctx.layer_painter(layer);
    painter.set_clip_rect(Rect::EVERYTHING);
    let rect = anchor.anchor_size(Pos2::ZERO, galley.size());
    painter.galley(rect.min.round(), galley, color.gamma_multiply(t.min(1.)));
}

impl MumblApp {
    pub(super) fn settings_onboarding(&mut self, ui: &mut Ui, phase: SessionPhase) {
        let mut ob = self
            .settings_cache
            .onboarding
            .take()
            .unwrap_or_else(|| Onboarding::new(&self.shared));
        let now = ui.input(|i| i.time);
        if ob.act_since.is_nan() {
            ob.act_since = now;
        }
        let dt = ob.last_time.map_or(0., |last| (now - last) as f32).min(0.1);
        ob.last_time = Some(now);
        let age = (now - ob.act_since) as f32;
        let rect = ui.max_rect();
        self.onboarding_model(ui, &mut ob, rect, phase);
        // Controls fade in behind each act's text, which arrives on its own.
        let stage = rect;
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            ui.set_opacity(enter(age, 0.15, 0.3));
            match ob.act {
                Act::Dash => self.onboarding_dash(ui, &mut ob, stage, now, dt, phase),
                Act::Type => self.onboarding_type(ui, &mut ob, stage, now, dt),
                Act::Speak => self.onboarding_speak(ui, &mut ob, stage, now, phase),
                Act::Reveal => self.onboarding_reveal(ui, &mut ob, stage, now),
            }
        });
        progress_dots(ui, rect, ob.act);
        ui.ctx().request_repaint();
        // Skip and Start dictating leave the page, which ends the onboarding.
        if self.settings_page == SettingsPage::Setup {
            self.settings_cache.onboarding = Some(ob);
        }
    }

    fn finish_onboarding(&mut self) {
        self.edit_config(|c| c.setup_done = true);
        self.navigate(SettingsPage::Dictation);
    }

    /// The corner pill: the speech model downloading, then ready. Skip sits
    /// opposite.
    fn onboarding_model(
        &mut self,
        ui: &mut Ui,
        ob: &mut Onboarding,
        rect: Rect,
        phase: SessionPhase,
    ) {
        let model = lock(&self.shared.config).model.clone();
        let profile = mumbl_asr::MODEL_PROFILES.iter().find(|p| p.name == model);
        let state = self.settings_cache.models().availability(&model, &model);
        if state == Availability::Missing
            && !ob.download_started
            && self.settings_cache.target.is_none()
            && !phase_busy(phase)
            && let Some(profile) = profile
        {
            ob.download_started = true;
            self.request_model(profile.name, model::Action::Install);
        }
        let label = profile.map_or(model.as_str(), |p| p.label);
        let downloading = self.settings_cache.target == Some(model.as_str());
        let fraction = profile
            .filter(|_| downloading)
            .and_then(|p| approximate_bytes(p.approximate_size))
            .map(|total| {
                let bytes = mumbl_asr::model_path(&model)
                    .with_added_extension("partial")
                    .metadata()
                    .map_or(0, |m| m.len());
                (bytes as f32 / total).clamp(0., 0.99)
            });
        let (text, color) = match (state, fraction) {
            (Availability::Selected, _) => (format!("{label} ready"), theme::ACCENT_TEXT),
            (_, Some(f)) => (format!("{label} · {:.0}%", f * 100.), theme::ACCENT_TEXT),
            (Availability::Checking, _) => ("Checking speech model…".to_owned(), theme::MUTED),
            _ => (format!("{label} needed"), theme::WARN),
        };
        let painter = ui.painter();
        let galley = painter.layout_no_wrap(text, FontId::proportional(12.), theme::TEXT);
        let pill = Rect::from_min_size(
            rect.left_top() + vec2(20., 18.),
            vec2(galley.size().x + 40., 28.),
        );
        painter.rect(
            pill,
            14.,
            theme::CARD.gamma_multiply(0.9),
            Stroke::new(1., theme::CARD_STROKE),
            egui::StrokeKind::Inside,
        );
        let dot = pos2(pill.left() + 16., pill.center().y);
        match fraction {
            Some(f) => {
                // A ring that fills as the model downloads.
                painter.circle_stroke(dot, 6., Stroke::new(2., theme::FIELD_HOVER));
                let points: Vec<Pos2> = (0..=32)
                    .map(|i| {
                        let a = -std::f32::consts::FRAC_PI_2
                            + f * std::f32::consts::TAU * i as f32 / 32.;
                        dot + Vec2::angled(a) * 6.
                    })
                    .collect();
                painter.add(egui::Shape::line(points, Stroke::new(2., color)));
            }
            None => {
                painter.circle_filled(dot, 4., color);
            }
        }
        painter.galley(
            pos2(pill.left() + 30., pill.center().y - galley.size().y / 2.),
            galley,
            theme::TEXT,
        );
        let skip = Rect::from_min_size(rect.right_top() + vec2(-90., 16.), vec2(72., 32.));
        let response = ui.put(
            skip,
            egui::Button::new(RichText::new("Skip").size(13.).color(theme::MUTED)).frame(false),
        );
        focus_ring(ui, &response, 6);
        if response.clicked() {
            self.finish_onboarding();
        }
    }

    fn onboarding_dash(
        &mut self,
        ui: &mut Ui,
        ob: &mut Onboarding,
        stage: Rect,
        now: f64,
        dt: f32,
        phase: SessionPhase,
    ) {
        if phase_busy(phase) {
            ob.microphone = None;
        } else if ob.listen && ob.microphone.is_none() && ob.microphone_error.is_none() {
            let source = lock(&self.shared.config).microphone.clone();
            match mumbl_audio::Recorder::start(source.as_deref()) {
                Ok(recorder) => ob.microphone = Some(recorder),
                Err(error) => ob.microphone_error = Some(format!("{error:#}")),
            }
        }
        let (loudness, peak) = ob
            .microphone
            .as_ref()
            .map_or((0., 0.), |r| (r.loudness(), r.level()));
        let energy = ob.meter.feed(loudness, peak);
        let target = if ob.microphone.is_some() { 1. } else { 0. };
        ob.morph += (target - ob.morph) * (dt * 5.).min(1.);
        // Raw loudness, not the ribbon's energy: the ribbon's automatic gain
        // stretches room noise to full height. 0.4 is about -35 dBFS RMS.
        if loudness > SPEECH_LOUDNESS {
            ob.heard += dt;
        }
        let center = stage.center() + vec2(0., 10.);
        if ob.heard >= HEARD_SECS && ob.heard_at.is_none() {
            ob.heard_at = Some(now);
        }
        let heard = ob.heard_at.map(|at| (now - at) as f32);
        let painter = ui.painter();
        let ctx = ui.ctx();
        let age = age_of(ob, now) as f32;
        // The greeting leaves quickly; the reply arrives a beat later.
        let lines = [
            (
                "Meet the dash.",
                "It lives at the bottom of your screen. Say something to wake it.",
            ),
            (
                "There you are.",
                "That ribbon is your voice. Now let's see how fast it is.",
            ),
        ];
        for (index, (title, subtitle)) in lines.into_iter().enumerate() {
            let shown = |delay: f32| match (index, heard) {
                (0, None) => enter(age, delay, 0.5),
                (0, Some(h)) => 1. - ease_out(h / 0.16),
                (_, None) => 0.,
                (_, Some(h)) => enter(h, 0.14 + delay, 0.5),
            };
            let at = center - vec2(0., 210.);
            arriving(
                ctx,
                ("title", index),
                at,
                Align2::CENTER_CENTER,
                title,
                40.,
                theme::TEXT,
                true,
                shown(0.),
            );
            let at = center - vec2(0., 164.);
            arriving(
                ctx,
                ("subtitle", index),
                at,
                Align2::CENTER_CENTER,
                subtitle,
                16.,
                theme::MUTED,
                false,
                shown(0.06),
            );
        }
        hero(ctx, center, ob.morph, energy, now as f32, &ob.meter, None);
        // One quiet ring answers when you are first heard.
        if let Some(h) = heard.filter(|h| *h < 0.9) {
            let t = ease_out(h / 0.9);
            painter.circle_stroke(
                center,
                90. + t * 160.,
                Stroke::new(1.5, theme::ACCENT_TEXT.gamma_multiply(0.35 * (1. - t))),
            );
        }
        let below = center + vec2(0., 140.);
        let status = match (&ob.microphone, &ob.microphone_error, heard) {
            (_, _, Some(_)) => ("Heard you".to_owned(), theme::ACCENT_TEXT),
            (Some(_), _, None) if age_of(ob, now) > 7. => (
                "Not hearing much. Try another microphone?".to_owned(),
                theme::WARN,
            ),
            (Some(_), _, None) => ("Listening".to_owned(), theme::ACCENT_TEXT),
            (None, Some(error), _) => (
                format!("Could not open the microphone. {error}"),
                theme::DANGER,
            ),
            (None, None, _) => ("Microphone paused".to_owned(), theme::MUTED),
        };
        let pulse = ((now * 3.).sin() * 0.5 + 0.5) as f32;
        let galley = painter.layout_no_wrap(status.0, FontId::proportional(13.), status.1);
        let line = Rect::from_center_size(below, galley.size() + vec2(18., 0.));
        painter.circle_filled(
            pos2(line.left() + 4., below.y),
            3.5,
            status.1.gamma_multiply(0.5 + 0.5 * pulse),
        );
        painter.galley(
            pos2(line.left() + 16., below.y - galley.size().y / 2.),
            galley,
            status.1,
        );
        let controls = Rect::from_center_size(below + vec2(0., 44.), vec2(stage.width(), 36.));
        centered_row(ui, controls, "controls", |ui| {
            ui.spacing_mut().item_spacing.x = 10.;
            self.onboarding_microphone(ui, ob);
            let ready = heard.is_some();
            if ready && primary_button(ui, "Start the race", true).clicked()
                || !ready && age_of(ob, now) > 7. && quiet_button(ui, "Continue anyway").clicked()
            {
                ob.go(Act::Type, now);
            }
        });
        if heard.is_some_and(|h| h as f64 > HEARD_BEAT) && ob.act == Act::Dash {
            ob.go(Act::Type, now);
        }
    }

    fn onboarding_microphone(&mut self, ui: &mut Ui, ob: &mut Onboarding) {
        let current = lock(&self.shared.config).microphone.clone();
        let mut next = current.clone();
        let desktop = self.settings_cache.desktop();
        let name = desktop
            .device(current.as_deref())
            .unwrap_or("System default")
            .to_owned();
        let response = value_button(ui, "Microphone", &name, Icon::Down);
        let default = desktop.device(None).map_or_else(
            || "System default".to_owned(),
            |name| format!("System default · {name}"),
        );
        dictation::picker(
            &response,
            320.,
            &mut next,
            std::iter::once((None, default.as_str())).chain(
                desktop
                    .sources()
                    .iter()
                    .map(|source| (Some(source.name.clone()), source.description.as_str())),
            ),
        );
        if next != current {
            self.edit_config(|c| c.microphone = next);
            // Reopen on the new device.
            ob.microphone = None;
            ob.microphone_error = None;
            ob.heard = 0.;
        }
    }

    fn onboarding_type(
        &mut self,
        ui: &mut Ui,
        ob: &mut Onboarding,
        stage: Rect,
        now: f64,
        dt: f32,
    ) {
        let target = ob.target();
        let length = target.chars().count();
        // Keys go straight to the race; there is no text field to focus.
        for event in ui.input(|i| i.events.clone()) {
            match event {
                egui::Event::Text(text) => {
                    for ch in text.chars() {
                        if ob.typed.chars().count() < length {
                            ob.typing_started.get_or_insert(now);
                            ob.typed.push(ch);
                        }
                    }
                }
                egui::Event::Key {
                    key: egui::Key::Backspace,
                    pressed: true,
                    ..
                } => {
                    ob.typed.pop();
                }
                _ => {}
            }
        }
        let count = ob.typed.chars().count();
        let elapsed = ob.typing_started.map_or(0., |at| (now - at) as f32);
        let errors = typos(target, &ob.typed);
        let center = stage.center();
        let painter = ui.painter();
        let ctx = ui.ctx();
        let age = age_of(ob, now) as f32;
        heading(
            ctx,
            center,
            age,
            "Round 1 of 2",
            "The race.",
            "Type the line. The clock starts on your first key.",
        );
        // The line: typed characters light up, mistakes turn red.
        let mut job = LayoutJob::default();
        let font = FontId::new(30., egui::FontFamily::Proportional);
        let typed: Vec<char> = ob.typed.chars().collect();
        for (index, ch) in target.chars().enumerate() {
            let format = match typed.get(index) {
                Some(&t) if t == ch => egui::TextFormat::simple(font.clone(), theme::TEXT),
                Some(_) => egui::TextFormat::simple(font.clone(), theme::DANGER),
                None => egui::TextFormat::simple(font.clone(), theme::MUTED.gamma_multiply(0.55)),
            };
            job.append(&ch.to_string(), 0., format);
        }
        job.wrap.max_width = (stage.width() - 80.).min(820.);
        let galley = painter.layout_job(job);
        let origin = center - vec2(galley.size().x / 2., 60.);
        let caret = galley
            .pos_from_cursor(egui::text::CCursor::new(count))
            .translate(origin.to_vec2());
        // The caret glides to each next letter rather than jumping, and
        // breathes until the first key.
        let goal = caret.left_top();
        let at = match ob.caret {
            Some(at) if at.distance(goal) < 200. => at.lerp(goal, 1. - (-dt * 28.).exp()),
            _ => goal,
        };
        ob.caret = Some(at);
        let breathe = if ob.typing_started.is_some() {
            1.
        } else {
            0.35 + 0.65 * ((now * 2.4).cos() * 0.5 + 0.5) as f32
        };
        painter.rect_filled(
            Rect::from_min_size(at + vec2(-1., 3.), vec2(2., caret.height() - 6.)),
            1.,
            theme::ACCENT_TEXT.gamma_multiply(breathe),
        );
        painter.galley(origin, galley, theme::TEXT);
        // Live stats.
        let wpm = if count > 0 {
            words_per_minute(count, elapsed)
        } else {
            0.
        };
        let stats_y = center.y + 70.;
        for (index, (value, label, color)) in [
            (format!("{elapsed:.1}s"), "TIME", theme::TEXT),
            (format!("{wpm:.0}"), "WPM", theme::ACCENT_TEXT),
            (
                errors.to_string(),
                "TYPOS",
                if errors > 0 {
                    theme::DANGER
                } else {
                    theme::TEXT
                },
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let x = center.x + (index as f32 - 1.) * 150.;
            text_at(painter, pos2(x, stats_y), &value, 34., color, true);
            text_at(
                painter,
                pos2(x, stats_y + 30.),
                label,
                11.,
                theme::MUTED,
                true,
            );
        }
        let done =
            count >= length || ui.input(|i| i.key_pressed(egui::Key::Enter)) && count * 2 >= length;
        if done {
            let secs = elapsed.max(0.2);
            ob.typing = Some(Score {
                secs,
                wpm: words_per_minute(length, secs),
                errors: errors + length.saturating_sub(count),
            });
            ob.since = self.shared.history_revision.load(Ordering::SeqCst);
            ob.go(Act::Speak, now);
        }
    }

    fn onboarding_speak(
        &mut self,
        ui: &mut Ui,
        ob: &mut Onboarding,
        stage: Rect,
        now: f64,
        phase: SessionPhase,
    ) {
        let target = ob.target();
        let age = (now - ob.act_since) as f32;
        let recording = phase == SessionPhase::Recording;
        if recording {
            ob.recording_since.get_or_insert(now);
        } else if let Some(since) = ob.recording_since.take() {
            ob.spoken_secs = Some((now - since) as f32);
        }
        if ob.spoken.is_none()
            && self.shared.history_revision.load(Ordering::SeqCst) > ob.since
            && let Some(entry) = lock(&self.shared.history).last()
        {
            ob.spoken = Some((entry.text.clone(), now));
        }
        let (loudness, peak) = if recording {
            lock(&self.shared.recorder)
                .as_ref()
                .map_or((0., 0.), |r| (r.loudness(), r.level()))
        } else {
            (0., 0.)
        };
        let energy = if recording {
            ob.meter.feed(loudness, peak)
        } else {
            ob.meter.finish();
            0.
        };
        let processing = phase_busy(phase) && !recording;
        let morph_target = if recording || processing { 1. } else { 0. };
        ob.morph += (morph_target - ob.morph) * 0.18;
        let center = stage.center();
        let painter = ui.painter();
        let ctx = ui.ctx();
        heading(ctx, center, age, "Round 2 of 2", "Now say it.", "");
        let at = center - vec2(0., 140.);
        let t = enter(age, 0.12, 0.5);
        arriving(
            ctx,
            "target",
            at,
            Align2::CENTER_CENTER,
            target,
            22.,
            theme::TEXT,
            false,
            t,
        );
        let hero_at = center + vec2(0., 10.);
        let busy = processing.then_some(now as f32);
        hero(ctx, hero_at, ob.morph, energy, now as f32, &ob.meter, busy);
        let model = lock(&self.shared.config).model.clone();
        let ready =
            self.settings_cache.models().availability(&model, &model) == Availability::Selected;
        let below = hero_at + vec2(0., 120.);
        if let Some((text, at)) = ob.spoken.clone() {
            let shown = self.fly_words(ui, &text, below, now - at);
            if shown && ob.speaking.is_none() {
                let secs = ob.spoken_secs.unwrap_or(1.).max(0.3);
                let errors = compare_words(target, &text)
                    .iter()
                    .filter(|(_, ok)| !ok)
                    .count();
                ob.speaking = Some(Score {
                    secs,
                    wpm: words_per_minute(text.trim().chars().count(), secs),
                    errors,
                });
            }
            let words = text.split_whitespace().count() as f64;
            if now - at > words * WORD_STAGGER + 1.1 {
                ob.go(Act::Reveal, now);
            }
        } else if recording {
            let secs = ob.recording_since.map_or(0., |s| (now - s) as f32);
            text_at(
                painter,
                below,
                &format!("{secs:.1}s"),
                34.,
                theme::ACCENT_TEXT,
                true,
            );
        } else if processing {
            text_at(painter, below, "Writing it down…", 16., theme::MUTED, false);
        } else if !ready {
            text_at(
                painter,
                below,
                "Warming up your speech model. The corner pill shows how far along it is.",
                15.,
                theme::WARN,
                false,
            );
        } else {
            let hold = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
            let row = Rect::from_center_size(below, vec2(stage.width(), 40.));
            centered_row(ui, row, "row", |ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                ui.label(RichText::new("Hold").size(16.));
                if hold {
                    key_cap(ui, "Ctrl");
                    ui.label(muted("+").size(14.));
                    key_cap(ui, "Super");
                } else {
                    ui.label(RichText::new("the dash at the bottom of your screen").size(16.));
                }
                ui.label(RichText::new("and read it aloud.").size(16.));
            });
        }
    }

    /// The take, one word at a time, each rising into place. True once every
    /// word has landed.
    fn fly_words(&self, ui: &Ui, text: &str, center: Pos2, since: f64) -> bool {
        let ctx = ui.ctx();
        let words: Vec<&str> = text.split_whitespace().collect();
        let widths: Vec<f32> = words
            .iter()
            .map(|w| galley(ctx, w, 26., theme::TEXT, true).size().x)
            .collect();
        let space = 9.;
        let width: f32 = widths.iter().map(|w| w + space).sum::<f32>() - space;
        let mut x = center.x - width / 2.;
        let mut all = true;
        for (index, (word, w)) in words.into_iter().zip(widths).enumerate() {
            let t = ((since - index as f64 * WORD_STAGGER) / 0.45) as f32;
            all &= t >= 1.;
            let at = pos2(x, center.y);
            let left = Align2::LEFT_CENTER;
            arriving(
                ctx,
                ("word", index),
                at,
                left,
                word,
                26.,
                theme::TEXT,
                true,
                ease_out(t),
            );
            x += w + space;
        }
        all
    }

    fn onboarding_reveal(&mut self, ui: &mut Ui, ob: &mut Onboarding, stage: Rect, now: f64) {
        let (Some(typing), Some(speaking)) = (ob.typing, ob.speaking) else {
            ob.go(Act::Speak, now);
            return;
        };
        let age = (now - ob.act_since) as f32;
        let center = stage.center();
        let painter = ui.painter().clone();
        let ctx = ui.ctx().clone();
        let mid = Align2::CENTER_CENTER;
        let t = enter(age, 0., 0.5);
        arriving(
            &ctx,
            "results",
            center - vec2(0., 250.),
            mid,
            "Results",
            13.,
            theme::ACCENT_TEXT,
            false,
            t,
        );
        // Two bars grow to your two speeds.
        let top = (typing.wpm).max(speaking.wpm).max(1.) * 1.08;
        let bar_width = (stage.width() - 120.).min(640.);
        let left = center.x - bar_width / 2.;
        for (index, (label, score, color)) in [
            ("You type", typing, theme::FIELD_HOVER),
            ("You speak", speaking, crate::palette::BRAND),
        ]
        .into_iter()
        .enumerate()
        {
            let y = center.y - 190. + index as f32 * 64.;
            // An ease-in-out for growth that happens on screen.
            let grow = ease_in_out((age - 0.2 - index as f32 * 0.2) / 0.9);
            let value = score.wpm * grow;
            painter.text(
                pos2(left, y - 20.),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(14.),
                theme::MUTED,
            );
            painter.text(
                pos2(left + bar_width, y - 20.),
                Align2::RIGHT_CENTER,
                format!("{value:.0} wpm"),
                FontId::new(16., crate::fonts::semibold()),
                theme::TEXT,
            );
            let track = Rect::from_min_size(pos2(left, y - 6.), vec2(bar_width, 14.));
            painter.rect_filled(track, 7., theme::CARD);
            let mut fill = track;
            fill.set_width((bar_width * score.wpm / top * grow).max(14.));
            painter.rect_filled(fill, 7., color);
        }
        let ratio = speaking.wpm / typing.wpm.max(1.);
        // The headline arrives once the bars have settled.
        let headline_at = 1.2;
        let headline_y = center.y - 20.;
        {
            let big = if ratio >= 1.05 {
                format!("{ratio:.1}× faster")
            } else {
                "Neck and neck".to_owned()
            };
            let t = enter(age, headline_at, 0.6);
            let at = pos2(center.x, headline_y);
            arriving(&ctx, "headline", at, mid, &big, 64., theme::TEXT, true, t);
            let caption = if ratio >= 1.05 {
                format!(
                    "Typed in {:.1}s with {} typos. Said in {:.1}s.",
                    typing.secs, typing.errors, speaking.secs
                )
            } else {
                "Say it in one breath and race again.".to_owned()
            };
            let t = enter(age, headline_at + 0.1, 0.5);
            let at = pos2(center.x, headline_y + 52.);
            arriving(
                &ctx,
                "caption",
                at,
                mid,
                &caption,
                15.,
                theme::MUTED,
                false,
                t,
            );
        }
        if age < headline_at + 0.25 {
            return;
        }
        // The rest fades in under the headline.
        ui.set_opacity(enter(age, headline_at + 0.25, 0.4));
        // What Mumbl heard: tap a missed word to teach it.
        let heard = ob
            .spoken
            .as_ref()
            .map_or("", |(t, _)| t.as_str())
            .to_owned();
        let words = compare_words(ob.target(), &heard);
        let missed = words.iter().any(|(_, ok)| !ok);
        let line = Rect::from_center_size(
            pos2(center.x, headline_y + 120.),
            vec2(stage.width() - 80., 40.),
        );
        let mut taught = None;
        centered_row(ui, line, "line", |ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            for (word, ok) in &words {
                let saved = ob.added.iter().any(|a| a == term(word));
                let text = RichText::new(word).size(20.);
                if *ok || saved {
                    let color = if saved {
                        theme::ACCENT_TEXT
                    } else {
                        theme::TEXT
                    };
                    ui.label(text.color(color));
                } else {
                    let response = ui
                        .add(
                            egui::Label::new(text.color(theme::WARN).underline())
                                .sense(egui::Sense::click()),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Teach Mumbl this word");
                    if response.clicked() {
                        taught = Some((term(word).to_owned(), response.rect.center()));
                    }
                }
            }
        });
        let chips_y = line.bottom() + 34.;
        let hint = if missed && ob.added.is_empty() {
            "Tap an underlined word to teach it to Mumbl."
        } else if ob.added.is_empty() {
            "Every word landed."
        } else {
            "Saved to your vocabulary."
        };
        text_at(
            &painter,
            pos2(center.x, chips_y),
            hint,
            13.,
            theme::MUTED,
            false,
        );
        if let Some((word, from)) = taught {
            if !lock(&self.shared.config)
                .vocabulary
                .iter()
                .any(|v| v.eq_ignore_ascii_case(&word))
            {
                let saved = word.clone();
                self.edit_config(|c| c.vocabulary.push(saved));
            }
            ob.added.push(word.clone());
            ob.flights.push(Flight {
                word,
                from,
                since: now,
            });
        }
        // Words in flight arc down into the vocabulary row.
        let chip_row = pos2(center.x, chips_y + 34.);
        ob.flights.retain(|flight| {
            let t = ((now - flight.since) / 0.45) as f32;
            if t >= 1. {
                return false;
            }
            // On-screen movement eases in and out, along a shallow arc.
            let e = ease_in_out(t);
            let arc = (t * std::f32::consts::PI).sin() * -40.;
            let at = flight.from.lerp(chip_row, e) + vec2(0., arc);
            let id = ("flight", flight.word.as_str());
            arriving(
                &ctx,
                id,
                at,
                mid,
                &flight.word,
                18.,
                theme::ACCENT_TEXT,
                true,
                1.,
            );
            true
        });
        if !ob.added.is_empty() {
            let row = Rect::from_center_size(chip_row, vec2(stage.width() - 80., 30.));
            centered_row(ui, row, "row", |ui| {
                for word in &ob.added {
                    chip(ui, word, theme::ACCENT_TEXT);
                }
            });
        }
        let buttons = Rect::from_center_size(chip_row + vec2(0., 70.), vec2(stage.width(), 40.));
        centered_row(ui, buttons, "buttons", |ui| {
            ui.spacing_mut().item_spacing.x = 12.;
            if quiet_button(ui, "Race again").clicked() {
                ob.restart_race(now);
            }
            if primary_button(ui, "Start dictating", true).clicked() {
                self.finish_onboarding();
            }
        });
    }
}

fn age_of(ob: &Onboarding, now: f64) -> f64 {
    now - ob.act_since
}

/// An act's heading: a small step label, the title and a line under it,
/// arriving one after another.
fn heading(ctx: &egui::Context, center: Pos2, age: f32, step: &str, title: &str, line: &str) {
    let mid = Align2::CENTER_CENTER;
    let rows = [
        (step, 13., theme::ACCENT_TEXT, false, -232.),
        (title, 40., theme::TEXT, true, -194.),
        (line, 16., theme::MUTED, false, -148.),
    ];
    for (index, (text, size, color, bold, y)) in rows.into_iter().enumerate() {
        let t = enter(age, index as f32 * 0.06, 0.5);
        let at = center + vec2(0., y);
        arriving(ctx, ("heading", index), at, mid, text, size, color, bold, t);
    }
}

/// Lays `add` out left to right, centred in `rect`. The row's width is
/// measured each frame and used on the next, as egui cannot centre a row of
/// several widgets in one pass.
fn centered_row<R>(ui: &mut Ui, rect: Rect, name: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let key = egui::Id::new(("onboarding-row", name));
    let width: f32 = ui.ctx().data(|d| d.get_temp(key)).unwrap_or(0.);
    let left = (rect.center().x - width / 2.).max(rect.left());
    let area = Rect::from_min_max(pos2(left, rect.top()), rect.max);
    let (result, measured) = ui
        .scope_builder(
            UiBuilder::new()
                .max_rect(area)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                let result = add(ui);
                (result, ui.min_rect().width())
            },
        )
        .inner;
    if (measured - width).abs() > 0.5 {
        ui.ctx().data_mut(|d| d.insert_temp(key, measured));
        ui.ctx().request_repaint();
    }
    result
}

/// The overlay's dash and recording pill, `HERO` times larger, on their own
/// layer so the scale applies to every shape at once.
#[allow(clippy::too_many_arguments)]
fn hero(
    ctx: &egui::Context,
    center: Pos2,
    morph: f32,
    energy: f32,
    time: f32,
    meter: &LevelMeter,
    processing: Option<f32>,
) {
    let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::new("onboarding-hero"));
    ctx.set_transform_layer(layer, TSTransform::new(center.to_vec2(), HERO));
    let mut painter = ctx.layer_painter(layer);
    // The clip is in the layer's own, unscaled coordinates.
    painter.set_clip_rect(Rect::from_center_size(Pos2::ZERO, vec2(600., 400.)));
    let visual = Rect::from_center_size(Pos2::ZERO, crate::overlay::OverlayMode::Recording.size());
    let size = vec2(
        egui::emath::lerp(36.0..=visual.width() - 4., morph),
        egui::emath::lerp(5.0..=visual.height() - 4., morph),
    );
    let pill = Rect::from_center_size(Pos2::ZERO, size);
    let radius = (size.y / 2.).min(24.) as u8;
    painter.rect_filled(
        pill,
        egui::CornerRadius::same(radius),
        crate::hover::PILL.gamma_multiply(morph),
    );
    MumblApp::paint_pill_border(&painter, pill, radius, morph);
    match processing {
        Some(time) => {
            for index in 0..3 {
                let lift = crate::overlay::processing_dot_lift(time, index);
                let at = pos2((index as f32 - 1.) * 14., 2. - lift * 6.);
                let color = crate::palette::BRAND_TEXT
                    .lerp_to_gamma(crate::palette::BRAND_HIGHLIGHT, lift)
                    .gamma_multiply(0.4 + 0.6 * lift);
                painter.circle_filled(at, 3.4 + lift * 0.8, color);
            }
        }
        None => {
            crate::overlay::paint_ribbon(&painter, visual, pill, energy, time, morph, meter, 1.)
        }
    }
}

/// The two steps along the bottom; the current one is a longer bar, and the
/// bars ease between lengths when the act changes.
fn progress_dots(ui: &Ui, rect: Rect, act: Act) {
    let painter = ui.painter();
    let current = if act == Act::Dash { 0 } else { 1 };
    let y = rect.bottom() - 34.;
    for (index, label) in ["Meet the dash", "The race"].into_iter().enumerate() {
        let x = rect.center().x + (index as f32 - 0.5) * 150.;
        let id = egui::Id::new(("onboarding-step", index));
        let active = ease_in_out(ui.ctx().animate_bool_with_time(id, index == current, 0.35));
        let color = if index <= current {
            theme::ACCENT_TEXT
        } else {
            theme::FIELD_HOVER
        };
        let bar = Rect::from_center_size(pos2(x, y), vec2(24. + 22. * active, 4.));
        painter.rect_filled(bar, 2., color);
        let text = theme::MUTED.lerp_to_gamma(theme::TEXT, active);
        painter.text(
            pos2(x, y + 16.),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(11.),
            text,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{compare_words, typos, words_per_minute};

    fn missed(expected: &str, heard: &str) -> Vec<String> {
        compare_words(expected, heard)
            .into_iter()
            .filter(|(_, ok)| !ok)
            .map(|(word, _)| word)
            .collect()
    }

    #[test]
    fn compares_words_ignoring_case_and_punctuation() {
        assert!(missed("Hello, world.", "hello world").is_empty());
        assert_eq!(
            missed(
                "Mumbl turns my voice into text.",
                "Mumble turns my voice into text"
            ),
            ["Mumbl"]
        );
        assert_eq!(missed("call Siobhan now", "call now"), ["Siobhan"]);
        assert_eq!(missed("a b c", ""), ["a", "b", "c"]);
        // Extra heard words never count against the sentence.
        assert!(missed("ship it", "um ship it please").is_empty());
        assert!(missed("wait — go", "wait go").is_empty());
    }

    #[test]
    fn scores_typing_and_speaking_alike() {
        // 50 characters in 12 seconds: 10 "words" in a fifth of a minute.
        assert_eq!(words_per_minute(50, 12.), 50.);
        assert_eq!(typos("ship it", "shop it"), 1);
        assert_eq!(typos("ship it", "ship"), 0);
    }
}
