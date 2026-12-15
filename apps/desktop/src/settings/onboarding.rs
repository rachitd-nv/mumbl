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
const VIOLET: Color32 = Color32::from_rgb(132, 82, 236);
const MINT: Color32 = Color32::from_rgb(92, 224, 178);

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

struct Particle {
    pos: Pos2,
    vel: Vec2,
    born: f64,
    life: f32,
    size: f32,
    color: Color32,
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
    particles: Vec<Particle>,
    last_time: Option<f64>,
    seed: u32,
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
    burst_done: bool,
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
            particles: Vec::new(),
            last_time: None,
            seed: 0x9e37_79b9,
            sentence: 0,
            typed: String::new(),
            typing_started: None,
            typing: None,
            recording_since: None,
            spoken_secs: None,
            since: shared.history_revision.load(Ordering::SeqCst),
            spoken: None,
            speaking: None,
            burst_done: false,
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

    fn random(&mut self) -> f32 {
        // xorshift: plenty for sparks, and deterministic for snapshots.
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed % 10_000) as f32 / 10_000.
    }

    fn burst(&mut self, at: Pos2, count: usize, speed: f32, now: f64, colors: &[Color32]) {
        for index in 0..count {
            let angle = self.random() * std::f32::consts::TAU;
            let velocity = speed * (0.35 + 0.65 * self.random());
            let life = 0.6 + 0.9 * self.random();
            let size = 1.5 + 2.5 * self.random();
            self.particles.push(Particle {
                pos: at,
                vel: Vec2::angled(angle) * velocity,
                born: now,
                life,
                size,
                color: colors[index % colors.len()],
            });
        }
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
        self.burst_done = false;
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

fn ease_out(t: f32) -> f32 {
    egui::emath::easing::cubic_out(t.clamp(0., 1.))
}

/// An overshooting ease for things that slam into place.
fn ease_back(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    let s = 1.70158;
    1. + (s + 1.) * (t - 1.).powi(3) + s * (t - 1.).powi(2)
}

fn text_at(painter: &egui::Painter, pos: Pos2, text: &str, size: f32, color: Color32, bold: bool) {
    let family = if bold {
        crate::fonts::semibold()
    } else {
        egui::FontFamily::Proportional
    };
    painter.text(
        pos,
        Align2::CENTER_CENTER,
        text,
        FontId::new(size, family),
        color,
    );
}

/// Slow drifting light behind everything: two soft blobs of the brand colours.
fn aurora(painter: &egui::Painter, rect: Rect, time: f32, warmth: f32) {
    let center = rect.center();
    for (index, color) in [crate::palette::BRAND, VIOLET].into_iter().enumerate() {
        let phase = index as f32 * 2.1;
        let at = center
            + vec2(
                (time * 0.13 + phase).sin() * rect.width() * 0.22,
                (time * 0.09 + phase).cos() * rect.height() * 0.16 - 40.,
            );
        let radius = rect.width().min(rect.height()) * 0.55;
        for ring in 0..18 {
            let r = radius * (1. - ring as f32 / 18.);
            painter.circle_filled(at, r, color.gamma_multiply(0.011 * (1. + warmth)));
        }
    }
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
        let warmth = ob.heard_at.map_or(0., |_| 1.) + if ob.act == Act::Reveal { 1. } else { 0. };
        aurora(ui.painter(), rect, now as f32, warmth);
        self.onboarding_model(ui, &mut ob, rect, phase);
        // Each act fades and lifts in.
        let enter = ease_out(age / 0.45);
        let lift = (1. - enter) * 18.;
        let stage = rect.translate(vec2(0., lift));
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            ui.set_opacity(enter);
            match ob.act {
                Act::Dash => self.onboarding_dash(ui, &mut ob, stage, now, dt, phase),
                Act::Type => self.onboarding_type(ui, &mut ob, stage, now),
                Act::Speak => self.onboarding_speak(ui, &mut ob, stage, now, phase),
                Act::Reveal => self.onboarding_reveal(ui, &mut ob, stage, now),
            }
        });
        progress_dots(ui.painter(), rect, ob.act);
        particles(ui.ctx(), &mut ob, now, dt);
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
            (Availability::Selected, _) => (format!("{label} ready"), MINT),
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
            let colors = [
                theme::ACCENT_TEXT,
                crate::palette::BRAND_HIGHLIGHT,
                VIOLET,
                MINT,
            ];
            ob.burst(center, 90, 420., now, &colors);
        }
        let heard = ob.heard_at.map(|at| (now - at) as f32);
        let painter = ui.painter();
        let (title, subtitle) = if heard.is_some() {
            (
                "There you are.",
                "That ribbon is your voice. Now let's see how fast it is.",
            )
        } else {
            (
                "Meet the dash.",
                "It lives at the bottom of your screen. Say something to wake it.",
            )
        };
        text_at(
            painter,
            center - vec2(0., 210.),
            title,
            40.,
            theme::TEXT,
            true,
        );
        text_at(
            painter,
            center - vec2(0., 164.),
            subtitle,
            16.,
            theme::MUTED,
            false,
        );
        let glow = (energy * 1.4).min(1.) + heard.map_or(0., |h| (1. - h / 1.2).max(0.));
        hero(
            ui.ctx(),
            center,
            ob.morph,
            energy,
            now as f32,
            &ob.meter,
            None,
            glow,
        );
        // A ring of light radiates once when you are first heard.
        if let Some(h) = heard.filter(|h| *h < 1.) {
            let r = 80. + h * 420.;
            painter.circle_stroke(
                center,
                r,
                Stroke::new(3. * (1. - h), theme::ACCENT_TEXT.gamma_multiply(1. - h)),
            );
        }
        let below = center + vec2(0., 140.);
        let status = match (&ob.microphone, &ob.microphone_error, heard) {
            (_, _, Some(_)) => ("Heard you".to_owned(), MINT),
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

    fn onboarding_type(&mut self, ui: &mut Ui, ob: &mut Onboarding, stage: Rect, now: f64) {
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
        kicker(painter, center - vec2(0., 230.), "ROUND 1 · TYPE IT");
        text_at(
            painter,
            center - vec2(0., 190.),
            "The race.",
            40.,
            theme::TEXT,
            true,
        );
        text_at(
            painter,
            center - vec2(0., 146.),
            "Type the line. The clock starts on your first key.",
            16.,
            theme::MUTED,
            false,
        );
        // The line: typed characters light up, mistakes glow red.
        let mut job = LayoutJob::default();
        let font = FontId::new(30., egui::FontFamily::Proportional);
        let typed: Vec<char> = ob.typed.chars().collect();
        for (index, ch) in target.chars().enumerate() {
            let format = match typed.get(index) {
                Some(&t) if t == ch => egui::TextFormat::simple(font.clone(), theme::TEXT),
                Some(_) => egui::TextFormat {
                    font_id: font.clone(),
                    color: theme::DANGER,
                    background: theme::DANGER.gamma_multiply(0.18),
                    ..Default::default()
                },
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
        // A glowing caret that blinks until typing starts.
        let blink = if ob.typing_started.is_some() {
            1.
        } else {
            ((now * 2.4).sin() * 0.5 + 0.5) as f32
        };
        painter.rect_filled(
            Rect::from_min_size(
                caret.left_top() + vec2(-1., 2.),
                vec2(3., caret.height() - 4.),
            ),
            1.5,
            theme::ACCENT_TEXT.gamma_multiply(blink),
        );
        painter.galley(origin, galley, theme::TEXT);
        // Sparks fly from each new key.
        if count > 0 && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Text(_)))) {
            let wrong = typed.last() != target.chars().nth(count - 1).as_ref();
            let colors = if wrong {
                [theme::DANGER, theme::WARN]
            } else {
                [theme::ACCENT_TEXT, crate::palette::BRAND_HIGHLIGHT]
            };
            ob.burst(caret.center(), 7, 140., now, &colors);
        }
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
        kicker(painter, center - vec2(0., 230.), "ROUND 2 · SAY IT");
        // "Now say it." slams in, overshooting a touch.
        let slam = ease_back(age / 0.4);
        let scale = 1.8 - 0.8 * slam;
        text_at(
            painter,
            center - vec2(0., 190.),
            "Now say it.",
            40. * scale,
            theme::TEXT.gamma_multiply(slam.min(1.)),
            true,
        );
        text_at(
            painter,
            center - vec2(0., 140.),
            target,
            22.,
            theme::MUTED,
            false,
        );
        let hero_at = center + vec2(0., 10.);
        hero(
            ui.ctx(),
            hero_at,
            ob.morph,
            energy,
            now as f32,
            &ob.meter,
            processing.then_some(now as f32),
            (energy * 1.4).min(1.),
        );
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
        let painter = ui.painter();
        let font = FontId::new(26., crate::fonts::semibold());
        let galleys: Vec<_> = text
            .split_whitespace()
            .map(|w| painter.layout_no_wrap(w.to_owned(), font.clone(), theme::TEXT))
            .collect();
        let space = 9.;
        let width: f32 = galleys.iter().map(|g| g.size().x + space).sum::<f32>() - space;
        let mut x = center.x - width / 2.;
        let mut all = true;
        for (index, galley) in galleys.into_iter().enumerate() {
            let t = ((since - index as f64 * WORD_STAGGER) / 0.35) as f32;
            all &= t >= 1.;
            let e = ease_back(t);
            let w = galley.size().x;
            if t > 0. {
                let pos = pos2(x, center.y - galley.size().y / 2. + (1. - e) * 26.);
                painter.galley(pos, galley, theme::TEXT.gamma_multiply(t.min(1.)));
            }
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
        kicker(&painter, center - vec2(0., 250.), "RESULTS");
        // Two bars race to your two speeds.
        let top = (typing.wpm).max(speaking.wpm).max(1.) * 1.08;
        let bar_width = (stage.width() - 120.).min(640.);
        let left = center.x - bar_width / 2.;
        for (index, (label, score, from, to)) in [
            ("You type", typing, theme::MUTED, theme::FIELD_HOVER),
            (
                "You speak",
                speaking,
                crate::palette::BRAND,
                crate::palette::BRAND_HIGHLIGHT,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let y = center.y - 190. + index as f32 * 64.;
            let grow = ease_out((age - 0.15 - index as f32 * 0.25) / 1.1);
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
            gradient(&painter, fill, from, to);
        }
        let ratio = speaking.wpm / typing.wpm.max(1.);
        let slam_at = 1.35;
        let slam = ease_back((age - slam_at) / 0.45);
        let headline_y = center.y - 20.;
        if age >= slam_at {
            if !ob.burst_done {
                ob.burst_done = true;
                let count = (60. + 30. * ratio.min(6.)) as usize;
                let colors = [crate::palette::BRAND_HIGHLIGHT, VIOLET, MINT, theme::WARN];
                ob.burst(pos2(center.x, headline_y), count, 520., now, &colors);
            }
            let big = if ratio >= 1.05 {
                format!("{ratio:.1}× faster")
            } else {
                "Neck and neck".to_owned()
            };
            text_at(
                &painter,
                pos2(center.x, headline_y),
                &big,
                64. * (2. - slam.min(1.)),
                theme::TEXT.gamma_multiply(slam.min(1.)),
                true,
            );
            let caption = if ratio >= 1.05 {
                format!(
                    "Typed in {:.1}s with {} typos. Said in {:.1}s.",
                    typing.secs, typing.errors, speaking.secs
                )
            } else {
                "Say it in one breath and race again.".to_owned()
            };
            text_at(
                &painter,
                pos2(center.x, headline_y + 52.),
                &caption,
                15.,
                theme::MUTED.gamma_multiply(slam.min(1.)),
                false,
            );
        }
        if age < slam_at + 0.3 {
            return;
        }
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
                    ui.label(text.color(if saved { MINT } else { theme::TEXT }));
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
            ob.burst(from, 24, 220., now, &[MINT, theme::ACCENT_TEXT]);
        }
        // Words in flight arc down into the vocabulary row.
        let chip_row = pos2(center.x, chips_y + 34.);
        ob.flights.retain(|flight| {
            let t = ((now - flight.since) / 0.55) as f32;
            if t >= 1. {
                return false;
            }
            let e = ease_out(t);
            let arc = (t * std::f32::consts::PI).sin() * -60.;
            let at = flight.from.lerp(chip_row, e) + vec2(0., arc);
            text_at(&painter, at, &flight.word, 20. - 6. * e, MINT, true);
            true
        });
        if !ob.added.is_empty() {
            let row = Rect::from_center_size(chip_row, vec2(stage.width() - 80., 30.));
            centered_row(ui, row, "row", |ui| {
                for word in &ob.added {
                    chip(ui, word, MINT);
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

fn kicker(painter: &egui::Painter, at: Pos2, text: &str) {
    let galley = painter.layout_no_wrap(
        text.to_owned(),
        FontId::new(11., crate::fonts::semibold()),
        theme::ACCENT_TEXT,
    );
    let pill = Rect::from_center_size(at, galley.size() + vec2(20., 10.));
    painter.rect_filled(pill, 11., theme::ACCENT.gamma_multiply(0.16));
    painter.galley(
        pill.center() - galley.size() / 2.,
        galley,
        theme::ACCENT_TEXT,
    );
}

/// A rounded bar whose colour runs left to right from `from` to `to`: two
/// round caps and a gradient strip between them.
fn gradient(painter: &egui::Painter, rect: Rect, from: Color32, to: Color32) {
    let radius = rect.height() / 2.;
    let cap = vec2(rect.height(), rect.height());
    painter.rect_filled(Rect::from_min_size(rect.left_top(), cap), radius, from);
    painter.rect_filled(
        Rect::from_min_size(rect.right_top() - vec2(cap.x, 0.), cap),
        radius,
        to,
    );
    let strip = rect.shrink2(vec2(radius, 0.));
    if strip.width() <= 0. {
        return;
    }
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(strip.left_top(), from);
    mesh.colored_vertex(strip.left_bottom(), from);
    mesh.colored_vertex(strip.right_top(), to);
    mesh.colored_vertex(strip.right_bottom(), to);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    painter.add(egui::Shape::mesh(mesh));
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
    glow: f32,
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
    // Soft light gathers around the pill as you speak.
    for ring in 1..=10 {
        let r = ring as f32 * 2.2;
        painter.rect_filled(
            pill.expand(r),
            radius as f32 + r,
            crate::palette::BRAND.gamma_multiply(0.035 * glow * (1. - ring as f32 / 11.)),
        );
    }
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

fn progress_dots(painter: &egui::Painter, rect: Rect, act: Act) {
    let acts = [("Meet the dash", Act::Dash), ("The race", Act::Type)];
    let current = if act == Act::Dash { 0 } else { 1 };
    let y = rect.bottom() - 34.;
    for (index, (label, _)) in acts.iter().enumerate() {
        let x = rect.center().x + (index as f32 - 0.5) * 150.;
        let active = index == current;
        let color = if index <= current {
            theme::ACCENT_TEXT
        } else {
            theme::FIELD_HOVER
        };
        let bar = Rect::from_center_size(pos2(x, y), vec2(if active { 46. } else { 24. }, 4.));
        painter.rect_filled(bar, 2., color);
        painter.text(
            pos2(x, y + 16.),
            Align2::CENTER_CENTER,
            *label,
            FontId::proportional(11.),
            if active { theme::TEXT } else { theme::MUTED },
        );
    }
}

/// Sparks: drift outward, fall a little, fade.
fn particles(ctx: &egui::Context, ob: &mut Onboarding, now: f64, dt: f32) {
    let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::new("onboarding-fx"));
    let painter = ctx.layer_painter(layer);
    ob.particles.retain_mut(|p| {
        let age = (now - p.born) as f32;
        if age >= p.life {
            return false;
        }
        p.vel = p.vel * (1. - 2.2 * dt) + vec2(0., 160. * dt);
        p.pos += p.vel * dt;
        let fade = 1. - age / p.life;
        painter.circle_filled(
            p.pos,
            p.size * (0.5 + 0.5 * fade),
            p.color.gamma_multiply(fade),
        );
        true
    });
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
