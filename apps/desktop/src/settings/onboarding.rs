//! First-run onboarding, drawn over the whole Settings window as a small
//! scene. It is 5:52 pm and three jobs stand between you and home: a commit
//! message you type, then a review reply and an email you say. The overlay's
//! own dash sits under the mock windows; waking it with your voice is the
//! microphone check. The clock keeps score, and the speech model downloads in
//! the top bar from the first frame.

use super::*;
use crate::overlay::{LevelMeter, MumblApp};
use egui::{
    Align, Align2, Color32, FontId, Layout, Pos2, Rect, Shape, Stroke, Ui, UiBuilder, Vec2,
    emath::TSTransform, pos2, text::LayoutJob, vec2,
};

/// The overlay's dash, drawn this many times its real size.
const DASH_ZOOM: f32 = 2.0;
/// Seconds of speech-level sound before the dash counts you as heard.
const HEARD_SECS: f32 = 0.9;
/// Recorder loudness that counts as speech rather than room noise.
const SPEECH_LOUDNESS: f32 = 0.4;
/// Pause on "There you are." before the first job opens by itself.
const HEARD_BEAT: f64 = 1.8;
/// Each spoken word lands this long after the previous one.
const WORD_STAGGER: f64 = 0.06;
/// The scene's clock starts at 5:52 pm, in minutes after midnight.
const CLOCK_START: f64 = 17. * 60. + 52.;
/// The mock windows' size.
const WINDOW: Vec2 = vec2(720., 260.);
/// Seconds the window stack takes to bring the next window forward.
const SHUFFLE: f32 = 0.7;
/// A finished job holds this long before the next window comes forward.
const DONE_BEAT: f64 = 0.9;

pub(crate) struct Job {
    pub(crate) name: &'static str,
    app: &'static str,
    title: &'static str,
    /// What to type or say.
    pub(crate) line: &'static str,
}

pub(crate) const JOBS: [Job; 3] = [
    Job {
        name: "Commit message",
        app: "Terminal",
        title: "~/mumbl",
        line: "Fix the crash when the microphone is unplugged",
    },
    Job {
        name: "Review reply",
        app: "Review",
        title: "#482 · Retry the audio device",
        line: "It often comes back a moment later, so one retry saves a false alarm.",
    },
    Job {
        name: "Email",
        app: "Mail",
        title: "New message",
        line: "The crash fix is merged and the build is green. See you tomorrow.",
    },
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Act {
    /// Say anything to wake the dash.
    Wake,
    /// One of `JOBS`: the first typed, the others said.
    Job(usize),
    Done,
}

impl Act {
    /// The window this act brings forward; the summary is window 3.
    fn window(self) -> f32 {
        match self {
            Self::Wake => -1.,
            Self::Job(index) => index as f32,
            Self::Done => 3.,
        }
    }

    fn captions(self, heard: bool) -> (&'static str, &'static str) {
        match self {
            Self::Wake if heard => ("There you are.", "Let's clear that list."),
            Self::Wake => (
                "Three things left before you head out.",
                "First, say anything so the dash at the bottom hears you.",
            ),
            Self::Job(0) => (
                "Type the commit message.",
                "The clock starts on your first key.",
            ),
            Self::Job(1) => ("Now answer Sam, out loud.", "Read the grey line."),
            Self::Job(_) => ("Last one. Say the email.", "Then you're out the door."),
            Self::Done => (
                "That's everything.",
                "Mumbl will be waiting at the bottom of your screen.",
            ),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Score {
    pub(super) secs: f32,
    pub(super) wpm: f32,
    pub(super) errors: usize,
}

pub(crate) struct Onboarding {
    pub(super) act: Act,
    /// When the current act began; NaN until the first frame sets it.
    pub(super) act_since: f64,
    /// The last act's captions, on their way out.
    leaving: Option<(&'static str, &'static str)>,
    /// Where the window stack stood when this act began.
    focus_from: f32,
    /// When the scene's clock started.
    pub(super) started: f64,
    /// The dash opens the microphone by itself. Tests turn this off.
    pub(super) listen: bool,
    microphone: Option<mumbl_audio::Recorder>,
    microphone_error: Option<String>,
    meter: LevelMeter,
    pub(super) morph: f32,
    /// Seconds of voice heard while waking the dash.
    pub(super) heard: f32,
    pub(super) heard_at: Option<f64>,
    download_started: bool,
    model_ready: bool,
    model_progress: Option<f32>,
    last_time: Option<f64>,
    /// The typing caret glides to its next spot instead of jumping.
    caret: Option<Pos2>,
    pub(super) typed: String,
    pub(super) typing_started: Option<f64>,
    pub(super) scores: [Option<Score>; 3],
    /// What each finished window says.
    pub(super) texts: [Option<String>; 3],
    recording_since: Option<f64>,
    spoken_secs: Option<f32>,
    /// History revision already accounted for; set when a said job opens.
    pub(super) since: Option<u64>,
    /// The current job's take and when it arrived.
    pub(super) take: Option<(String, f64)>,
    /// When the current job was finished.
    pub(super) done_at: Option<f64>,
    pub(super) added: Vec<String>,
}

impl Onboarding {
    pub(super) fn new() -> Self {
        Self {
            act: Act::Wake,
            act_since: f64::NAN,
            leaving: None,
            focus_from: -1.,
            started: f64::NAN,
            listen: true,
            microphone: None,
            microphone_error: None,
            meter: LevelMeter::new(),
            morph: 0.,
            heard: 0.,
            heard_at: None,
            download_started: false,
            model_ready: false,
            model_progress: None,
            last_time: None,
            caret: None,
            typed: String::new(),
            typing_started: None,
            scores: [None; 3],
            texts: [None, None, None],
            recording_since: None,
            spoken_secs: None,
            since: None,
            take: None,
            done_at: None,
            added: Vec::new(),
        }
    }

    /// The window stack's position: the window in front, fractional while
    /// the windows trade places.
    fn focus(&self, now: f64) -> f32 {
        let to = self.act.window();
        let t = ease_in_out((now - self.act_since) as f32 / SHUFFLE);
        self.focus_from + (to - self.focus_from) * t
    }

    fn go(&mut self, act: Act, now: f64) {
        self.focus_from = self.focus(now);
        self.leaving = Some(self.act.captions(self.heard_at.is_some()));
        self.act = act;
        self.act_since = now;
        // Jobs dictate for real, which needs the microphone.
        self.microphone = None;
        self.take = None;
        self.done_at = None;
        self.recording_since = None;
        self.spoken_secs = None;
        self.since = None;
    }

    fn restart(&mut self, now: f64) {
        self.typed.clear();
        self.typing_started = None;
        self.caret = None;
        self.scores = [None; 3];
        self.texts = [None, None, None];
        self.started = now;
        self.go(Act::Job(0), now);
    }

    /// The scene's clock, which stops once everything is done.
    fn clock(&self, now: f64) -> String {
        let end = if self.act == Act::Done {
            self.act_since
        } else {
            now
        };
        let minutes = (CLOCK_START + (end - self.started).max(0.) / 60.) as u32;
        let hour = (minutes / 60 + 11) % 12 + 1;
        let suffix = if minutes / 60 % 24 >= 12 { "pm" } else { "am" };
        format!("{hour}:{:02} {suffix}", minutes % 60)
    }
}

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
            .unwrap_or_else(Onboarding::new);
        let now = ui.input(|i| i.time);
        if ob.act_since.is_nan() {
            ob.act_since = now;
            ob.started = now;
        }
        let dt = ob.last_time.map_or(0., |last| (now - last) as f32).min(0.1);
        ob.last_time = Some(now);
        let rect = ui.max_rect();
        let bar = Rect::from_min_size(rect.min, vec2(rect.width(), 52.));
        let desk = Rect::from_min_max(pos2(rect.left(), bar.bottom()), rect.max);
        let center = desk.center().round();
        self.onboarding_bar(ui, &mut ob, bar, phase, now);
        let energy = self.onboarding_listen(&mut ob, phase, now, dt);
        if ob.act == Act::Job(0) && ob.done_at.is_none() {
            onboarding_keys(ui, &mut ob, now);
        }
        self.onboarding_take(&mut ob, phase, now);
        captions(ui.ctx(), &ob, center, now);
        deck(ui, &mut ob, center, now, dt);
        let saying = matches!(ob.act, Act::Job(index) if index > 0);
        let processing = saying && phase_busy(phase) && phase != SessionPhase::Recording;
        dash(
            ui.ctx(),
            center + vec2(0., 200.),
            ob.morph,
            energy,
            now as f32,
            &ob.meter,
            processing.then_some(now as f32),
        );
        let row = Rect::from_center_size(center + vec2(0., 272.), vec2(desk.width(), 36.));
        let age = (now - ob.act_since) as f32;
        let mut closed = false;
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            ui.set_opacity(enter(age, 0.3, 0.3));
            match ob.act {
                Act::Wake => self.onboarding_wake(ui, &mut ob, row, now),
                // The terminal shows its own clock.
                Act::Job(0) => {}
                Act::Job(index) => self.onboarding_say(ui, &mut ob, row, now, phase, index),
                Act::Done => closed = self.onboarding_done(ui, &mut ob, row, now),
            }
        });
        if let (Act::Job(index), Some(done)) = (ob.act, ob.done_at)
            && now - done > DONE_BEAT
        {
            let next = if index + 1 < JOBS.len() {
                Act::Job(index + 1)
            } else {
                Act::Done
            };
            ob.go(next, now);
        }
        ui.ctx().request_repaint();
        // Skip and Start dictating leave the page, which ends the onboarding.
        if !closed && self.settings_page == SettingsPage::Setup {
            self.settings_cache.onboarding = Some(ob);
        }
    }

    fn finish_onboarding(&mut self) {
        self.edit_config(|c| c.setup_done = true);
        self.navigate(SettingsPage::Dictation);
    }

    /// The top bar: the speech model on the left, the scene's clock in the
    /// middle, Skip on the right.
    fn onboarding_bar(
        &mut self,
        ui: &mut Ui,
        ob: &mut Onboarding,
        bar: Rect,
        phase: SessionPhase,
        now: f64,
    ) {
        ui.painter().hline(
            bar.x_range(),
            bar.bottom() - 0.5,
            Stroke::new(1., theme::CARD_STROKE),
        );
        self.onboarding_model(ui, ob, bar, phase);
        let left = match ob.act {
            Act::Wake => 3,
            Act::Job(index) => JOBS.len() - index - usize::from(ob.done_at.is_some()),
            Act::Done => 0,
        };
        let mut job = LayoutJob::default();
        job.append(
            &ob.clock(now),
            0.,
            egui::TextFormat::simple(font(13., true), theme::TEXT),
        );
        let rest = if left == 0 {
            "  ·  all done".to_owned()
        } else {
            format!("  ·  {left} left")
        };
        job.append(
            &rest,
            0.,
            egui::TextFormat::simple(font(13., false), theme::MUTED),
        );
        let galley = ui.ctx().fonts_mut(|f| f.layout_job(job));
        let at = (bar.center() - galley.size() / 2.).round();
        ui.painter().galley(at, galley, theme::TEXT);
    }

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
        ob.model_ready = state == Availability::Selected;
        ob.model_progress = fraction;
        let (text, color) = match (state, fraction) {
            (Availability::Selected, _) => (format!("{label} ready"), theme::ACCENT_TEXT),
            (_, Some(f)) => (format!("{label} · {:.0}%", f * 100.), theme::ACCENT_TEXT),
            (Availability::Checking, _) => ("Checking speech model…".to_owned(), theme::MUTED),
            _ => (format!("{label} needed"), theme::WARN),
        };
        let painter = ui.painter();
        let galley = painter.layout_no_wrap(text, FontId::proportional(12.), theme::TEXT);
        let pill = Rect::from_min_size(
            rect.left_top() + vec2(16., 12.),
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
        let skip = Rect::from_min_size(rect.right_top() + vec2(-88., 10.), vec2(72., 32.));
        let response = ui.put(
            skip,
            egui::Button::new(egui::RichText::new("Skip").size(13.).color(theme::MUTED))
                .frame(false),
        );
        focus_ring(ui, &response, 6);
        if response.clicked() {
            self.finish_onboarding();
        }
    }

    /// Feeds the dash: the microphone while it wakes, the real recording
    /// while you dictate a job. Returns the ribbon's energy.
    fn onboarding_listen(
        &mut self,
        ob: &mut Onboarding,
        phase: SessionPhase,
        now: f64,
        dt: f32,
    ) -> f32 {
        let saying = matches!(ob.act, Act::Job(index) if index > 0);
        let (loudness, peak, live) = if ob.act == Act::Wake {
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
            (loudness, peak, ob.microphone.is_some())
        } else if saying && phase == SessionPhase::Recording {
            let (loudness, peak) = lock(&self.shared.recorder)
                .as_ref()
                .map_or((0., 0.), |r| (r.loudness(), r.level()));
            (loudness, peak, true)
        } else {
            (0., 0., false)
        };
        let energy = if live {
            ob.meter.feed(loudness, peak)
        } else {
            ob.meter.finish();
            0.
        };
        let open = live || saying && phase_busy(phase);
        let target = if open { 1. } else { 0. };
        ob.morph += (target - ob.morph) * (1. - (-dt * 10.).exp());
        if ob.act == Act::Wake {
            // Raw loudness, not the ribbon's energy: the ribbon's automatic
            // gain stretches room noise to full height. 0.4 is about -35 dBFS.
            if loudness > SPEECH_LOUDNESS {
                ob.heard += dt;
            }
            if ob.heard >= HEARD_SECS && ob.heard_at.is_none() {
                ob.heard_at = Some(now);
            }
            if ob.heard_at.is_some_and(|at| now - at > HEARD_BEAT) {
                ob.go(Act::Job(0), now);
            }
        }
        energy
    }

    /// A said job's take: times the recording, picks up the dictation and
    /// scores it once every word has landed.
    fn onboarding_take(&mut self, ob: &mut Onboarding, phase: SessionPhase, now: f64) {
        let Act::Job(index) = ob.act else { return };
        if index == 0 || ob.done_at.is_some() {
            return;
        }
        if phase == SessionPhase::Recording {
            ob.recording_since.get_or_insert(now);
        } else if let Some(since) = ob.recording_since.take() {
            ob.spoken_secs = Some((now - since) as f32);
        }
        let revision = self.shared.history_revision.load(Ordering::SeqCst);
        let since = *ob.since.get_or_insert(revision);
        if revision > since
            && let Some(entry) = lock(&self.shared.history).last()
        {
            // A new take replaces one Mumbl misheard.
            ob.since = Some(revision);
            ob.take = Some((entry.text.clone(), now));
            ob.scores[index] = None;
        }
        if let Some((text, at)) = &ob.take
            && ob.scores[index].is_none()
            && now - at > landing(text)
        {
            let secs = ob.spoken_secs.unwrap_or(1.).max(0.3);
            let errors = missed(JOBS[index].line, text).len();
            ob.scores[index] = Some(Score {
                secs,
                wpm: words_per_minute(text.trim().chars().count(), secs),
                errors,
            });
            ob.texts[index] = Some(text.clone());
            if errors == 0 {
                ob.done_at = Some(now);
            }
        }
    }

    fn onboarding_wake(&mut self, ui: &mut Ui, ob: &mut Onboarding, row: Rect, now: f64) {
        let heard = ob.heard_at.is_some();
        let waited = now - ob.act_since > 7.;
        let (status, color) = match (&ob.microphone, &ob.microphone_error, heard) {
            (_, _, true) => ("Heard you".to_owned(), theme::ACCENT_TEXT),
            (Some(_), _, false) if waited => (
                "Not hearing much. Another microphone?".to_owned(),
                theme::WARN,
            ),
            (Some(_), _, false) => ("Listening".to_owned(), theme::ACCENT_TEXT),
            (None, Some(error), _) => (
                format!("Could not open the microphone. {error}"),
                theme::DANGER,
            ),
            (None, None, _) => ("Microphone paused".to_owned(), theme::MUTED),
        };
        let pulse = ((now * 3.).sin() * 0.5 + 0.5) as f32;
        centered_row(ui, row, "wake", |ui| {
            ui.spacing_mut().item_spacing.x = 10.;
            let (dot, _) = ui.allocate_exact_size(vec2(8., 8.), egui::Sense::hover());
            ui.painter()
                .circle_filled(dot.center(), 3.5, color.gamma_multiply(0.5 + 0.5 * pulse));
            ui.label(egui::RichText::new(status).size(13.).color(color));
            ui.add_space(6.);
            self.onboarding_microphone(ui, ob);
            if heard && primary_button(ui, "Let's go", true).clicked()
                || !heard && waited && quiet_button(ui, "Start anyway").clicked()
            {
                ob.go(Act::Job(0), now);
            }
        });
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

    /// Under the dash while you say a job: how to dictate, the recording's
    /// clock, or the words Mumbl missed, each one a tap from the vocabulary.
    fn onboarding_say(
        &mut self,
        ui: &mut Ui,
        ob: &mut Onboarding,
        row: Rect,
        now: f64,
        phase: SessionPhase,
        index: usize,
    ) {
        if ob.done_at.is_some() {
            return;
        }
        let misheard = ob.scores[index]
            .filter(|score| score.errors > 0)
            .and(ob.take.as_ref())
            .map(|(text, _)| missed(JOBS[index].line, text));
        if let Some(words) = misheard {
            centered_row(ui, row, "missed", |ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                ui.label(muted("Mumbl missed").size(13.));
                for word in words {
                    if ob.added.contains(&word) {
                        chip(ui, &word, theme::ACCENT_TEXT);
                    } else if quiet_button(ui, &format!("Teach \u{201c}{word}\u{201d}")).clicked() {
                        let known = lock(&self.shared.config)
                            .vocabulary
                            .iter()
                            .any(|v| v.eq_ignore_ascii_case(&word));
                        if !known {
                            let saved = word.clone();
                            self.edit_config(|c| c.vocabulary.push(saved));
                        }
                        ob.added.push(word);
                    }
                }
                ui.label(muted("or say it again.").size(13.));
                ui.add_space(6.);
                if primary_button(ui, "Next", true).clicked() {
                    ob.done_at = Some(now);
                }
            });
            return;
        }
        if ob.take.is_some() {
            return;
        }
        let painter = ui.painter();
        let mid = Align2::CENTER_CENTER;
        if phase == SessionPhase::Recording {
            let secs = ob.recording_since.map_or(0., |s| now - s);
            let text = format!("{secs:.1} s");
            painter.text(row.center(), mid, text, font(15., true), theme::ACCENT_TEXT);
        } else if phase_busy(phase) {
            painter.text(
                row.center(),
                mid,
                "Writing it down…",
                font(14., false),
                theme::MUTED,
            );
        } else if !ob.model_ready {
            let progress = ob
                .model_progress
                .map_or(String::new(), |f| format!(" · {:.0}%", f * 100.));
            let text = format!("Your speech model is still downloading{progress}");
            painter.text(row.center(), mid, text, font(14., false), theme::WARN);
        } else {
            let hold = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
            centered_row(ui, row, "hold", |ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                ui.label(egui::RichText::new("Hold").size(14.));
                if hold {
                    key_cap(ui, "Ctrl");
                    ui.label(muted("+").size(13.));
                    key_cap(ui, "Super");
                } else {
                    ui.label(
                        egui::RichText::new("the dash at the bottom of your screen").size(14.),
                    );
                }
                ui.label(egui::RichText::new("and say it.").size(14.));
            });
        }
    }

    /// True once Start dictating has closed Settings.
    fn onboarding_done(&mut self, ui: &mut Ui, ob: &mut Onboarding, row: Rect, now: f64) -> bool {
        centered_row(ui, row, "done", |ui| {
            ui.spacing_mut().item_spacing.x = 12.;
            if quiet_button(ui, "Run it again").clicked() {
                ob.restart(now);
            }
            let start = primary_button(ui, "Start dictating", true).clicked();
            if start {
                self.edit_config(|c| c.setup_done = true);
                self.close_settings();
            }
            start
        })
    }
}

/// Keys go straight into the terminal; there is no text field to focus.
fn onboarding_keys(ui: &Ui, ob: &mut Onboarding, now: f64) {
    let target = JOBS[0].line;
    let length = target.chars().count();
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
    if count >= length || ui.input(|i| i.key_pressed(egui::Key::Enter)) && count * 2 >= length {
        let secs = ob
            .typing_started
            .map_or(0., |at| (now - at) as f32)
            .max(0.2);
        ob.scores[0] = Some(Score {
            secs,
            wpm: words_per_minute(length, secs),
            errors: typos(target, &ob.typed) + length.saturating_sub(count),
        });
        ob.texts[0] = Some(ob.typed.clone());
        ob.done_at = Some(now);
    }
}

/// Seconds until every word of a take has landed.
fn landing(text: &str) -> f64 {
    text.split_whitespace().count() as f64 * WORD_STAGGER + 0.4
}

/// Words of `expected` that `heard` lacks, as they belong in the vocabulary.
fn missed(expected: &str, heard: &str) -> Vec<String> {
    compare_words(expected, heard)
        .into_iter()
        .filter(|(_, ok)| !ok)
        .map(|(word, _)| term(&word).to_owned())
        .collect()
}

/// The act's two lines above the windows. The last act's lines leave
/// quickly and the new ones arrive a beat later.
fn captions(ctx: &egui::Context, ob: &Onboarding, center: Pos2, now: f64) {
    let heard = ob.heard_at.filter(|_| ob.act == Act::Wake);
    let age = (now - heard.unwrap_or(ob.act_since)) as f32;
    let leaving = match heard {
        Some(_) => Some(Act::Wake.captions(false)),
        None => ob.leaving,
    };
    let mid = Align2::CENTER_CENTER;
    let (title_at, line_at) = (center - vec2(0., 236.), center - vec2(0., 200.));
    if let Some((title, line)) = leaving
        && age < 0.2
    {
        let t = 1. - ease_out(age / 0.18);
        arriving(
            ctx,
            "caption-out",
            title_at,
            mid,
            title,
            30.,
            theme::TEXT,
            true,
            t,
        );
        arriving(
            ctx,
            "caption-out-line",
            line_at,
            mid,
            line,
            16.,
            theme::MUTED,
            false,
            t,
        );
    }
    let (title, line) = ob.act.captions(heard.is_some());
    let delay = if leaving.is_some() { 0.14 } else { 0. };
    let t = enter(age, delay, 0.5);
    arriving(
        ctx,
        "caption",
        title_at,
        mid,
        title,
        30.,
        theme::TEXT,
        true,
        t,
    );
    let t = enter(age, delay + 0.06, 0.5);
    arriving(
        ctx,
        "caption-line",
        line_at,
        mid,
        line,
        16.,
        theme::MUTED,
        false,
        t,
    );
}

/// The stack of mock windows. The current job's window sits in front;
/// the ones to come wait behind it, each a little smaller and dimmer, and
/// finished ones slide away to the left.
fn deck(ui: &Ui, ob: &mut Onboarding, center: Pos2, now: f64, dt: f32) {
    let focus = ob.focus(now);
    let mut order: Vec<(usize, f32)> = (0..=JOBS.len()).map(|i| (i, i as f32 - focus)).collect();
    // Back to front; windows on their way out pass over the next one.
    order.sort_by(|a, b| b.1.total_cmp(&a.1));
    let home = center - vec2(0., 10.);
    for (index, d) in order {
        // Waiting windows stay opaque, so nothing shows through the one in
        // front, and dim under a veil of the window colour instead.
        let (offset, scale, opacity, veil) = if d >= 0. {
            (
                vec2(0., -16. * d),
                1. - 0.05 * d,
                (3. - d).min(1.),
                (0.4 * d).min(1.),
            )
        } else {
            (vec2(d * 520., 0.), 1. + 0.03 * d, 1. + 1.4 * d, 0.)
        };
        if opacity <= 0.01 {
            continue;
        }
        let mut at = home + offset;
        // At rest, whole pixels keep the text sharp.
        if (d - d.round()).abs() < 1e-3 {
            at = at.round();
        }
        let shapes = window(ui.ctx(), ob, index, now, dt);
        // Each window is laid out once around its own centre, then moved and
        // scaled as a whole, so it glides at sub-pixel steps.
        let transform = TSTransform::new(at.to_vec2(), scale);
        let mut painter = ui.painter().clone();
        painter.set_opacity(opacity.min(1.));
        for mut shape in shapes {
            shape.transform(transform);
            painter.add(shape);
        }
        if veil > 0. {
            let rect = transform * Rect::from_center_size(Pos2::ZERO, WINDOW);
            painter.rect_filled(rect, 12. * scale, theme::WINDOW.gamma_multiply(veil));
        }
    }
}

/// Whether job `index` is finished.
fn finished(ob: &Onboarding, index: usize) -> bool {
    match ob.act {
        Act::Wake => false,
        Act::Job(current) => current > index || current == index && ob.done_at.is_some(),
        Act::Done => true,
    }
}

/// One mock window's shapes, around its own centre.
fn window(ctx: &egui::Context, ob: &mut Onboarding, index: usize, now: f64, dt: f32) -> Vec<Shape> {
    let rect = Rect::from_center_size(Pos2::ZERO, WINDOW);
    let mut s = Vec::new();
    let (app, title) = JOBS
        .get(index)
        .map_or(("Today", "Wrap-up"), |j| (j.app, j.title));
    let shadow = egui::epaint::Shadow {
        offset: [0, 14],
        blur: 36,
        spread: 0,
        color: Color32::from_black_alpha(110),
    };
    s.push(Shape::Rect(shadow.as_shape(rect, 12)));
    s.push(Shape::Rect(egui::epaint::RectShape::new(
        rect,
        12,
        theme::CARD,
        Stroke::new(1., theme::CARD_STROKE),
        egui::StrokeKind::Inside,
    )));
    let bar_y = rect.top() + 36.;
    s.push(Shape::line_segment(
        [pos2(rect.left(), bar_y), pos2(rect.right(), bar_y)],
        Stroke::new(1., theme::CARD_STROKE),
    ));
    let title_y = rect.top() + 18.;
    put(
        &mut s,
        galley(ctx, app, 12., theme::MUTED, true),
        pos2(rect.left() + 16., title_y),
        Align2::LEFT_CENTER,
    );
    put(
        &mut s,
        galley(ctx, title, 12., theme::MUTED, false),
        pos2(0., title_y),
        Align2::CENTER_CENTER,
    );
    let close = pos2(rect.right() - 20., title_y);
    for (a, b) in [
        (vec2(-4., -4.), vec2(4., 4.)),
        (vec2(-4., 4.), vec2(4., -4.)),
    ] {
        s.push(Shape::line_segment(
            [close + a, close + b],
            Stroke::new(1.2, theme::MUTED.gamma_multiply(0.6)),
        ));
    }
    let body = Rect::from_min_max(rect.min + vec2(24., 56.), rect.max - vec2(24., 20.));
    match index {
        0 => terminal(&mut s, ctx, ob, body, now, dt),
        1 => review(&mut s, ctx, ob, body, now),
        2 => mail(&mut s, ctx, ob, body, now),
        _ => summary(&mut s, ctx, ob, body, now),
    }
    s
}

fn put(s: &mut Vec<Shape>, galley: std::sync::Arc<egui::Galley>, at: Pos2, anchor: Align2) {
    let rect = anchor.anchor_size(at, galley.size());
    s.push(Shape::galley(rect.min.round(), galley, theme::TEXT));
}

fn mono(
    ctx: &egui::Context,
    text: &str,
    size: f32,
    color: Color32,
) -> std::sync::Arc<egui::Galley> {
    let job = LayoutJob::simple_singleline(text.to_owned(), FontId::monospace(size), color);
    ctx.fonts_mut(|f| f.layout_job(job))
}

/// A check and a word in the window's corner once its job is done.
fn stamp(s: &mut Vec<Shape>, ctx: &egui::Context, body: Rect, text: &str) {
    let galley = galley(ctx, text, 12., theme::ACCENT_TEXT, true);
    let right = body.right_bottom() + vec2(0., 8.);
    let width = galley.size().x;
    put(s, galley, right, Align2::RIGHT_CENTER);
    let tick = right - vec2(width + 16., 0.);
    s.push(Shape::line(
        vec![tick, tick + vec2(3.5, 3.5), tick + vec2(10., -4.)],
        Stroke::new(1.6, theme::ACCENT_TEXT),
    ));
}

/// Job one: a commit message typed against the clock.
fn terminal(
    s: &mut Vec<Shape>,
    ctx: &egui::Context,
    ob: &mut Onboarding,
    body: Rect,
    now: f64,
    dt: f32,
) {
    let target = JOBS[0].line;
    let mut y = body.top();
    put(
        s,
        mono(ctx, "~/mumbl on main", 13., theme::ACCENT_TEXT),
        pos2(body.left(), y),
        Align2::LEFT_TOP,
    );
    y += 26.;
    let prefix = "$ git commit -m \"";
    let format = |color| egui::TextFormat::simple(FontId::monospace(15.), color);
    let mut job = LayoutJob::default();
    job.append(prefix, 0., format(theme::MUTED));
    // Typed letters light up, mistakes turn red, the rest waits in grey.
    let typed: Vec<char> = ob.typed.chars().collect();
    for (index, ch) in target.chars().enumerate() {
        let color = match typed.get(index) {
            Some(&t) if t == ch => theme::TEXT,
            Some(_) => theme::DANGER,
            None => theme::MUTED.gamma_multiply(0.45),
        };
        job.append(&ch.to_string(), 0., format(color));
    }
    job.append("\"", 0., format(theme::MUTED));
    job.wrap.max_width = body.width();
    let line = ctx.fonts_mut(|f| f.layout_job(job));
    let origin = pos2(body.left(), y);
    if ob.act == Act::Job(0) && ob.done_at.is_none() {
        let count = typed.len().min(target.chars().count());
        let cursor = line
            .pos_from_cursor(egui::text::CCursor::new(prefix.chars().count() + count))
            .translate(origin.to_vec2());
        // The caret glides to each next letter, and breathes until the first key.
        let goal = cursor.left_top();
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
        s.push(Shape::rect_filled(
            Rect::from_min_size(at + vec2(0., 2.), vec2(2., cursor.height() - 4.)),
            1.,
            theme::ACCENT_TEXT.gamma_multiply(breathe),
        ));
    }
    y += line.size().y + 12.;
    s.push(Shape::galley(origin, line, theme::TEXT));
    if finished(ob, 0) {
        let text = ob.texts[0].as_deref().unwrap_or(target);
        put(
            s,
            mono(ctx, &format!("[main 3f2a1c9] {text}"), 13., theme::MUTED),
            pos2(body.left(), y),
            Align2::LEFT_TOP,
        );
        let summary = " 1 file changed, 4 insertions(+), 1 deletion(-)";
        put(
            s,
            mono(ctx, summary, 13., theme::MUTED),
            pos2(body.left(), y + 20.),
            Align2::LEFT_TOP,
        );
        stamp(s, ctx, body, "Committed");
    } else if let Some(started) = ob.typing_started {
        let secs = (now - started) as f32;
        let wpm = words_per_minute(ob.typed.chars().count(), secs);
        let errors = typos(target, &ob.typed);
        let plural = if errors == 1 { "" } else { "s" };
        let text = format!("{secs:.1} s  ·  {wpm:.0} wpm  ·  {errors} typo{plural}");
        put(
            s,
            mono(ctx, &text, 12., theme::MUTED),
            body.right_bottom() + vec2(0., 8.),
            Align2::RIGHT_CENTER,
        );
    }
}

/// The grey line to say, or the take landing word by word.
fn speech(
    s: &mut Vec<Shape>,
    ctx: &egui::Context,
    ob: &Onboarding,
    index: usize,
    at: Pos2,
    width: f32,
    now: f64,
) {
    let font = FontId::proportional(15.);
    let take = match ob.act {
        Act::Job(current) if current == index => {
            ob.take.as_ref().map(|(t, at)| (t.as_str(), now - at))
        }
        _ => ob.texts[index].as_deref().map(|t| (t, 10.)),
    };
    let mut job = LayoutJob::default();
    match take {
        None => job.append(
            JOBS[index].line,
            0.,
            egui::TextFormat::simple(font, theme::MUTED.gamma_multiply(0.6)),
        ),
        Some((text, age)) => {
            for (number, word) in text.split_whitespace().enumerate() {
                let t = ease_out(((age - number as f64 * WORD_STAGGER) / 0.3) as f32);
                let word = if number == 0 {
                    word.to_owned()
                } else {
                    format!(" {word}")
                };
                job.append(
                    &word,
                    0.,
                    egui::TextFormat::simple(font.clone(), theme::TEXT.gamma_multiply(t)),
                );
            }
        }
    }
    job.wrap.max_width = width;
    let galley = ctx.fonts_mut(|f| f.layout_job(job));
    put(s, galley, at, Align2::LEFT_TOP);
}

/// Job two: Sam asks a question on a pull request.
fn review(s: &mut Vec<Shape>, ctx: &egui::Context, ob: &Onboarding, body: Rect, now: f64) {
    let red = Color32::from_rgb(255, 140, 140);
    let green = Color32::from_rgb(140, 226, 165);
    let mut y = body.top();
    for (code, color) in [
        ("-     return Err(DeviceLost);", red),
        ("+     retry_once(open_device)?;", green),
    ] {
        let row = Rect::from_min_size(pos2(body.left(), y), vec2(body.width(), 22.));
        s.push(Shape::rect_filled(row, 4., color.gamma_multiply(0.1)));
        put(
            s,
            mono(ctx, code, 13., color),
            pos2(row.left() + 10., row.center().y),
            Align2::LEFT_CENTER,
        );
        y += 24.;
    }
    y += 14.;
    let avatar = pos2(body.left() + 12., y + 12.);
    s.push(Shape::circle_filled(
        avatar,
        12.,
        theme::ACCENT.gamma_multiply(0.4),
    ));
    put(
        s,
        galley(ctx, "S", 12., theme::ACCENT_TEXT, true),
        avatar,
        Align2::CENTER_CENTER,
    );
    let text_x = body.left() + 34.;
    put(
        s,
        galley(ctx, "Sam", 13., theme::TEXT, true),
        pos2(text_x, y),
        Align2::LEFT_TOP,
    );
    let question = "Why retry here instead of failing right away?";
    put(
        s,
        galley(ctx, question, 14., theme::TEXT, false),
        pos2(text_x, y + 20.),
        Align2::LEFT_TOP,
    );
    y += 54.;
    let reply = Rect::from_min_max(
        pos2(body.left(), y),
        pos2(body.right(), body.bottom() - 16.),
    );
    s.push(Shape::Rect(egui::epaint::RectShape::new(
        reply,
        8,
        theme::FIELD,
        Stroke::new(1., theme::CARD_STROKE),
        egui::StrokeKind::Inside,
    )));
    speech(
        s,
        ctx,
        ob,
        1,
        reply.min + vec2(12., 9.),
        reply.width() - 24.,
        now,
    );
    if finished(ob, 1) {
        stamp(s, ctx, body, "Replied");
    }
}

/// Job three: the email that says you are done.
fn mail(s: &mut Vec<Shape>, ctx: &egui::Context, ob: &Onboarding, body: Rect, now: f64) {
    let mut y = body.top();
    for (label, value) in [("To", "Team"), ("Subject", "Wrapping up for today")] {
        put(
            s,
            galley(ctx, label, 13., theme::MUTED, false),
            pos2(body.left(), y),
            Align2::LEFT_TOP,
        );
        put(
            s,
            galley(ctx, value, 13., theme::TEXT, false),
            pos2(body.left() + 72., y),
            Align2::LEFT_TOP,
        );
        y += 28.;
        s.push(Shape::line_segment(
            [pos2(body.left(), y - 8.), pos2(body.right(), y - 8.)],
            Stroke::new(1., theme::CARD_STROKE),
        ));
    }
    speech(s, ctx, ob, 2, pos2(body.left(), y + 4.), body.width(), now);
    if finished(ob, 2) {
        stamp(s, ctx, body, "Sent");
    }
}

/// The last card: when you got out, and how each job went.
fn summary(s: &mut Vec<Shape>, ctx: &egui::Context, ob: &Onboarding, body: Rect, now: f64) {
    let headline = format!("Out the door at {}.", ob.clock(now));
    put(
        s,
        galley(ctx, &headline, 26., theme::TEXT, true),
        body.left_top(),
        Align2::LEFT_TOP,
    );
    let mut y = body.top() + 50.;
    for (index, job) in JOBS.iter().enumerate() {
        let how = if index == 0 { "Typed" } else { "Said" };
        let (secs, wpm) = ob.scores[index].map_or(("–".to_owned(), "–".to_owned()), |score| {
            (
                format!("{:.1} s", score.secs),
                format!("{:.0} wpm", score.wpm),
            )
        });
        put(
            s,
            galley(ctx, job.name, 14., theme::TEXT, false),
            pos2(body.left(), y),
            Align2::LEFT_TOP,
        );
        put(
            s,
            galley(ctx, how, 14., theme::MUTED, false),
            pos2(body.left() + 220., y),
            Align2::LEFT_TOP,
        );
        put(
            s,
            galley(ctx, &secs, 14., theme::MUTED, false),
            pos2(body.right() - 130., y),
            Align2::RIGHT_TOP,
        );
        put(
            s,
            galley(ctx, &wpm, 14., theme::TEXT, true),
            pos2(body.right(), y),
            Align2::RIGHT_TOP,
        );
        y += 26.;
    }
    y += 6.;
    s.push(Shape::line_segment(
        [pos2(body.left(), y), pos2(body.right(), y)],
        Stroke::new(1., theme::CARD_STROKE),
    ));
    y += 14.;
    let said: Vec<f32> = ob.scores[1..].iter().flatten().map(|s| s.wpm).collect();
    let verdict = match (ob.scores[0], said.is_empty()) {
        (Some(typed), false) => {
            let ratio = said.iter().sum::<f32>() / said.len() as f32 / typed.wpm.max(1.);
            if ratio >= 1.05 {
                format!("Speaking was {ratio:.1}× faster than typing.")
            } else {
                "Typing kept up this time. Try saying it in one breath.".to_owned()
            }
        }
        _ => String::new(),
    };
    put(
        s,
        galley(ctx, &verdict, 16., theme::ACCENT_TEXT, true),
        pos2(body.left(), y),
        Align2::LEFT_TOP,
    );
}

/// The overlay's dash and recording pill, `DASH_ZOOM` times larger, on their
/// own layer so the scale applies to every shape at once.
fn dash(
    ctx: &egui::Context,
    center: Pos2,
    morph: f32,
    energy: f32,
    time: f32,
    meter: &LevelMeter,
    processing: Option<f32>,
) {
    let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::new("onboarding-dash"));
    ctx.set_transform_layer(layer, TSTransform::new(center.to_vec2(), DASH_ZOOM));
    let mut painter = ctx.layer_painter(layer);
    // The clip is in the layer's own, unscaled coordinates.
    painter.set_clip_rect(Rect::from_center_size(Pos2::ZERO, vec2(400., 200.)));
    let visual = Rect::from_center_size(Pos2::ZERO, crate::overlay::OverlayMode::Recording.size());
    let size = vec2(
        egui::emath::lerp(36.0..=visual.width() - 4., morph),
        egui::emath::lerp(5.0..=visual.height() - 4., morph),
    );
    let pill = Rect::from_center_size(Pos2::ZERO, size);
    let radius = (size.y / 2.).min(24.);
    painter.rect_filled(pill, radius, crate::hover::PILL.gamma_multiply(morph));
    // One device pixel once enlarged, like the overlay's own hairline.
    let px = 1. / (painter.pixels_per_point() * DASH_ZOOM);
    painter.rect_stroke(
        pill.shrink(px / 2.),
        radius,
        Stroke::new(px, Color32::WHITE.gamma_multiply(0.08 * morph)),
        egui::StrokeKind::Middle,
    );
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
        None => crate::overlay::paint_ribbon(
            &painter, visual, pill, energy, time, morph, meter, 1., DASH_ZOOM,
        ),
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
