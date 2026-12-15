//! First-run onboarding, drawn over the whole Settings window as a small
//! scene. Three jobs stand between you and home: a commit
//! message you type, then a review reply and an email you say. The overlay's
//! own dash sits under the mock windows; waking it with your voice is the
//! microphone check. Your own clock keeps score, and the speech model downloads in
//! the top bar from the first frame.

use super::*;
use crate::overlay::{LevelMeter, MumblApp};
use egui::{
    Align, Align2, Color32, FontId, Layout, Pos2, Rect, Shape, Stroke, Ui, UiBuilder, Vec2,
    emath::TSTransform, pos2, text::LayoutJob, vec2,
};

/// The overlay's dash, drawn this many times its real size.
const DASH_ZOOM: f32 = 2.0;
/// Seconds of voice before the dash counts you as heard.
const HEARD_SECS: f32 = 0.6;
/// How far above the room's noise floor, on the loudness scale (about 28 dB
/// wide), counts as a voice: roughly 6 dB.
const SPEECH_ABOVE_FLOOR: f32 = 0.22;
/// Below this loudness, about -43 dBFS, nothing counts as a voice, however
/// quiet the room.
const SPEECH_MIN: f32 = 0.1;
/// Pause on "There you are." before the first job opens by itself.
const HEARD_BEAT: f64 = 1.8;
/// Each spoken word lands this long after the previous one.
const WORD_STAGGER: f64 = 0.06;
/// The mock windows' size.
const WINDOW: Vec2 = vec2(720., 260.);
/// A finished window leaves this fast: exits are quick and travel little.
const EXIT: f32 = 0.25;
/// The next window settles forward over this long, a beat after the exit
/// starts.
const SETTLE: f32 = 0.4;
const SETTLE_DELAY: f32 = 0.06;
/// A finished job holds this long before the next window comes forward.
const DONE_BEAT: f64 = 1.2;
/// The Polish page selects its draft from this many seconds in, over
/// `SELECT_SECS`, as if dragged with the mouse.
const SELECT_FROM: f32 = 0.7;
const SELECT_SECS: f32 = 0.9;
/// The Polish page's draft, which the page selects for you.
pub(super) const ROUGH: &str =
    "So um, I think we should, like, merge the crash fix tonight and, uh, tell the team.";
/// What Polish makes of `ROUGH`; shown as is when no local model is set up.
pub(super) const SMOOTH: &str = "I think we should merge the crash fix tonight and tell the team.";

pub(crate) struct Job {
    pub(crate) name: &'static str,
    app: &'static str,
    title: &'static str,
    /// What to type or say.
    pub(crate) line: &'static str,
    /// The window's submit button.
    action: &'static str,
}

pub(crate) const JOBS: [Job; 3] = [
    Job {
        name: "Commit message",
        app: "Terminal",
        title: "~/mumbl",
        line: "Fix the crash when the microphone is unplugged",
        action: "Commit",
    },
    Job {
        name: "Review reply",
        app: "Review",
        title: "#482 · Retry the audio device",
        line: "It often comes back a moment later, so one retry saves a false alarm.",
        action: "Reply",
    },
    Job {
        name: "Email",
        app: "Mail",
        title: "New message",
        line: "The crash fix is merged and the build is green. See you tomorrow.",
        action: "Send",
    },
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Act {
    /// Say anything to wake the dash.
    Wake,
    /// One of `JOBS`: the first typed, the others said.
    Job(usize),
    Done,
    /// A last page that shows Polish, a local transform.
    Polish,
}

/// Mock windows: the three jobs, the summary and the Polish demo.
const WINDOWS: usize = JOBS.len() + 2;

impl Act {
    /// The window this act brings forward; the summary is window 3 and the
    /// Polish demo window 4.
    fn window(self) -> f32 {
        match self {
            Self::Wake => -1.,
            Self::Job(index) => index as f32,
            Self::Done => 3.,
            Self::Polish => 4.,
        }
    }

    /// The act's title, its key words between asterisks, and the line under it.
    fn captions(self, heard: bool) -> (&'static str, &'static str) {
        match self {
            Self::Wake if heard => ("There *you* are.", "Let's clear that list."),
            Self::Wake => (
                "*Three things* left before you head out.",
                "First, say anything so the dash at the bottom hears you.",
            ),
            Self::Job(0) => (
                "Type the *commit message*.",
                "The clock starts on your first key. Press Enter when you're done.",
            ),
            Self::Job(1) => ("Now answer *Sam*, out loud.", "Read the grey line."),
            Self::Job(_) => ("Last one. Say the *email*.", "Then you're out the door."),
            Self::Done => (
                "That's *everything*.",
                "Each speed is in words per minute, so different lengths compare fairly.",
            ),
            Self::Polish => (
                "One more thing: *Polish*.",
                "Highlight text in any app and Mumbl's transform shortcut tidies it.",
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
    /// Local time at `started`, in minutes after midnight.
    pub(super) clock_start: f64,
    /// The dash opens the microphone by itself. Tests turn this off.
    pub(super) listen: bool,
    microphone: Option<mumbl_audio::Recorder>,
    microphone_error: Option<String>,
    meter: LevelMeter,
    pub(super) morph: f32,
    /// Seconds of voice heard while waking the dash.
    pub(super) heard: f32,
    /// The room's loudness without you: follows quiet moments down quickly
    /// and creeps up slowly.
    floor: Option<f32>,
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
    /// When the last job was finished; the clock stops there.
    finished_at: Option<f64>,
    pub(super) added: Vec<String>,
    /// A local model at work on the Polish page's draft.
    polishing: Option<std::sync::mpsc::Receiver<anyhow::Result<String>>>,
    /// The polished draft and when it arrived.
    pub(super) polished: Option<(String, f64)>,
    /// Replaces the Polish page's note: an error, or why it shows the example.
    polish_note: Option<String>,
}

impl Onboarding {
    pub(super) fn new() -> Self {
        Self {
            act: Act::Wake,
            act_since: f64::NAN,
            leaving: None,
            focus_from: -1.,
            started: f64::NAN,
            clock_start: crate::history::local_minutes_now(),
            listen: true,
            microphone: None,
            microphone_error: None,
            meter: LevelMeter::new(),
            morph: 0.,
            heard: 0.,
            floor: None,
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
            finished_at: None,
            added: Vec::new(),
            polishing: None,
            polished: None,
            polish_note: None,
        }
    }

    /// Whether the dash takes dictation in this act.
    fn saying(&self) -> bool {
        matches!(self.act, Act::Job(index) if index > 0)
    }

    /// How much of the Polish page's draft is selected, 0 to 1.
    fn selected(&self, now: f64) -> f32 {
        if self.polished.is_some() || self.polishing.is_some() {
            return 1.;
        }
        ease_in_out(((now - self.act_since) as f32 - SELECT_FROM) / SELECT_SECS)
    }

    /// The window stack's position: the window in front, fractional while
    /// the windows trade places.
    fn focus(&self, now: f64) -> f32 {
        let to = self.act.window();
        let age = (now - self.act_since) as f32;
        let t = ease_out((age - SETTLE_DELAY) / SETTLE);
        self.focus_from + (to - self.focus_from) * t
    }

    /// How far finished windows have left, 0 to 1.
    fn exit(&self, now: f64) -> f32 {
        ease_out((now - self.act_since) as f32 / EXIT)
    }

    fn go(&mut self, act: Act, now: f64) {
        if act == Act::Done {
            self.finished_at = Some(now);
        }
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
        self.polishing = None;
        self.polished = None;
        self.polish_note = None;
    }

    fn restart(&mut self, now: f64) {
        self.typed.clear();
        self.typing_started = None;
        self.caret = None;
        self.scores = [None; 3];
        self.texts = [None, None, None];
        self.finished_at = None;
        self.clock_start += (now - self.started).max(0.) / 60.;
        self.started = now;
        self.go(Act::Job(0), now);
    }

    /// Your local time, which stops once everything is done.
    fn clock(&self, now: f64) -> String {
        let end = self.finished_at.unwrap_or(now);
        let minutes = (self.clock_start + (end - self.started).max(0.) / 60.) as u32;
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

/// The hour of `minutes` after midnight, 0 to 23.
fn hour_of(minutes: f64) -> u32 {
    (minutes / 60.) as u32 % 24
}

/// Draws `galley` centred on `at`, faded by `alpha`.
fn put_galley(painter: &egui::Painter, galley: std::sync::Arc<egui::Galley>, at: Pos2, alpha: f32) {
    let rect = Align2::CENTER_CENTER.anchor_size(at, galley.size());
    painter.add(multiply(
        Shape::galley(rect.min.round(), galley, theme::TEXT),
        alpha,
    ));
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
        self.onboarding_polish_job(&mut ob, now);
        captions(ui.ctx(), &ob, center, now);
        deck(ui, &mut ob, center, now, dt);
        let processing = ob.saying() && phase_busy(phase) && phase != SessionPhase::Recording
            || ob.polishing.is_some();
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
                Act::Done => self.onboarding_done(ui, &mut ob, row, now),
                Act::Polish => closed = self.onboarding_polish(ui, &mut ob, row, now),
            }
        });
        // Enter does each step's main action.
        if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            match ob.act {
                Act::Wake if ob.heard_at.is_some() || now - ob.act_since > 7. => {
                    ob.go(Act::Job(0), now);
                }
                // Once the take has landed, Enter accepts it, misheard or not.
                Act::Job(index)
                    if index > 0 && ob.done_at.is_none() && ob.scores[index].is_some() =>
                {
                    ob.done_at = Some(now);
                }
                Act::Done => ob.go(Act::Polish, now),
                // Like the shortcut, Enter polishes once the draft is selected.
                Act::Polish if ob.polished.is_none() && ob.selected(now) >= 1. => {
                    self.start_polish(&mut ob, now);
                }
                Act::Polish if !closed && ob.polished.is_some() => {
                    self.start_dictating();
                    closed = true;
                }
                _ => {}
            }
        }
        if let (Act::Job(index), Some(done)) = (ob.act, ob.done_at)
            && now - done > DONE_BEAT
        {
            let next = if index + 1 < JOBS.len() {
                Act::Job(index + 1)
            } else {
                Act::Done
            };
            ob.go(next, now);
            // Only dictation from here on counts toward the next job.
            ob.since = Some(self.shared.history_revision.load(Ordering::SeqCst));
        }
        ui.ctx().request_repaint();
        // Skip and Start dictating leave the page, which ends the onboarding.
        let open = !closed && self.settings_page == SettingsPage::Setup;
        // Dictation during the onboarding skips local transforms, so the takes
        // are what was said; Polish gets its own page at the end instead.
        self.shared.onboarding_active.store(open, Ordering::SeqCst);
        if open {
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
        // Finishing a job fills its segment under the clock.
        let (done, rolling) = match ob.act {
            Act::Wake => (0, None),
            Act::Job(index) => (index, ob.done_at.map(|at| (now - at) as f32)),
            Act::Done | Act::Polish => (JOBS.len(), None),
        };
        let fill = done as f32 + rolling.map_or(0., |t| ease_in_out(t / 0.6));
        let ctx = ui.ctx();
        let painter = ui.painter();
        let x = bar.center().x;
        // A letter-spaced eyebrow over the clock; it changes once all is done.
        let part_of_day = match hour_of(ob.clock_start) {
            0..12 => "THIS MORNING",
            12..17 => "THIS AFTERNOON",
            _ => "THIS EVENING",
        };
        let finished = match ob.act {
            Act::Done | Act::Polish => ob
                .finished_at
                .map_or(1., |at| enter((now - at) as f32, 0., 0.35)),
            _ => 0.,
        };
        for (text, alpha) in [(part_of_day, 1. - finished), ("ALL DONE", finished)] {
            if alpha <= 0. {
                continue;
            }
            let job = LayoutJob::single_section(
                text.to_owned(),
                egui::TextFormat {
                    font_id: font(10., true),
                    color: theme::MUTED,
                    extra_letter_spacing: 1.6,
                    ..Default::default()
                },
            );
            let eyebrow = ctx.fonts_mut(|f| f.layout_job(job));
            let at = pos2(x, bar.top() + 11.);
            put_galley(painter, eyebrow, at, alpha);
        }
        let time = galley(ctx, &ob.clock(now), 18., theme::TEXT, false);
        put_galley(painter, time, pos2(x, bar.top() + 27.), 1.);
        // Three hairline segments, one per job.
        const SEGMENT: f32 = 18.;
        const SEGMENT_GAP: f32 = 4.;
        let total = SEGMENT * JOBS.len() as f32 + SEGMENT_GAP * (JOBS.len() - 1) as f32;
        let mut left = (x - total / 2.).round();
        let y = bar.top() + 44.;
        for index in 0..JOBS.len() {
            let segment = Rect::from_min_size(pos2(left, y), vec2(SEGMENT, 2.));
            painter.rect_filled(segment, 1., theme::FIELD_HOVER);
            let lit = (fill - index as f32).clamp(0., 1.);
            if lit > 0. {
                let segment = Rect::from_min_size(segment.min, vec2(SEGMENT * lit, 2.));
                painter.rect_filled(segment, 1., theme::ACCENT_TEXT);
            }
            left += SEGMENT + SEGMENT_GAP;
        }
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
        let saying = ob.saying();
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
        let mut energy = if live {
            ob.meter.feed(loudness, peak)
        } else {
            ob.meter.finish();
            0.
        };
        if ob.act == Act::Wake && live {
            let floor = ob.floor.get_or_insert(loudness);
            *floor = if loudness < *floor {
                loudness
            } else {
                *floor + (loudness - *floor) * (dt * 0.05).min(1.)
            };
            // The ribbon's automatic gain would stretch room noise to full
            // height; here it answers only to sound above the room.
            energy = ((loudness - *floor) / 0.45).clamp(0., 1.);
        }
        let open = live || saying && phase_busy(phase);
        let target = if open { 1. } else { 0. };
        ob.morph += (target - ob.morph) * (1. - (-dt * 10.).exp());
        if ob.act == Act::Wake {
            let floor = ob.floor.unwrap_or(0.);
            if loudness > SPEECH_MIN && loudness - floor > SPEECH_ABOVE_FLOOR {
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

    /// On the Polish page: the transform shortcut starts a polish, and a
    /// finished one lands.
    fn onboarding_polish_job(&mut self, ob: &mut Onboarding, now: f64) {
        // A press from before the page opened does not count.
        let pressed = self
            .shared
            .onboarding_transform
            .swap(false, Ordering::SeqCst);
        if ob.act != Act::Polish {
            return;
        }
        if pressed && ob.polished.is_none() {
            self.start_polish(ob, now);
        }
        if let Some(receiver) = &ob.polishing {
            match receiver.try_recv() {
                Ok(Ok(text)) => ob.polished = Some((text, now)),
                Ok(Err(error)) => ob.polish_note = Some(format!("Polish could not run: {error:#}")),
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
            }
            ob.polishing = None;
        }
    }

    /// Polishes the draft with the local model, or shows the example when
    /// there is none.
    fn start_polish(&self, ob: &mut Onboarding, now: f64) {
        if ob.polishing.is_some() {
            return;
        }
        let mut config = lock(&self.shared.config).transforms.clone();
        // The page shows Polish, whichever mode the shortcut is set to.
        config.mode = mumbl_core::TransformMode::Polish;
        ob.polish_note = None;
        if !config.enabled || config.model.trim().is_empty() {
            ob.polish_note = Some(
                "No local model is set up yet, so this is what Polish would do. Set it up \
                 with Ollama; nothing leaves your computer."
                    .to_owned(),
            );
            ob.polished = Some((SMOOTH.to_owned(), now));
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(crate::transforms::transform(&config, ROUGH, || true));
        });
        ob.polishing = Some(receiver);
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
            if heard && pill_button(ui, "Let's go", true, true).clicked()
                || !heard && waited && pill_button(ui, "Start anyway", false, true).clicked()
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
            ob.floor = None;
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
                    } else if pill_button(
                        ui,
                        &format!("Teach \u{201c}{word}\u{201d}"),
                        false,
                        false,
                    )
                    .clicked()
                    {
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
                if pill_button(ui, "Next", true, true).clicked() {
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
                how_to_say(ui, hold, "and say it.");
            });
        }
    }

    fn onboarding_done(&mut self, ui: &mut Ui, ob: &mut Onboarding, row: Rect, now: f64) {
        centered_row(ui, row, "done", |ui| {
            ui.spacing_mut().item_spacing.x = 12.;
            if pill_button(ui, "Run it again", false, false).clicked() {
                ob.restart(now);
            }
            if pill_button(ui, "Next", true, true).clicked() {
                ob.go(Act::Polish, now);
            }
        });
    }

    /// The Polish page's buttons: Polish first, then the way out. True once
    /// Start dictating has closed Settings.
    fn onboarding_polish(&mut self, ui: &mut Ui, ob: &mut Onboarding, row: Rect, now: f64) -> bool {
        if ob.polishing.is_some() {
            let text = "Polishing on this computer…";
            let painter = ui.painter();
            painter.text(
                row.center(),
                Align2::CENTER_CENTER,
                text,
                font(14., false),
                theme::MUTED,
            );
            return false;
        }
        if ob.polished.is_none() {
            if ob.selected(now) >= 1. {
                centered_row(ui, row, "polish-it", |ui| {
                    ui.spacing_mut().item_spacing.x = 8.;
                    ui.label(egui::RichText::new("Press").size(14.));
                    key_cap(ui, "Super");
                    ui.label(muted("+").size(13.));
                    key_cap(ui, "R");
                    ui.label(egui::RichText::new("to polish the selection").size(14.));
                    ui.label(muted("· no shortcut? press Enter").size(13.));
                });
            }
            return false;
        }
        let ready = !lock(&self.shared.config).transforms.model.is_empty();
        centered_row(ui, row, "polish", |ui| {
            ui.spacing_mut().item_spacing.x = 12.;
            if !ready && pill_button(ui, "Set up Polish", false, false).clicked() {
                self.edit_config(|c| c.setup_done = true);
                self.navigate(SettingsPage::Transforms);
                return true;
            }
            let start = pill_button(ui, "Start dictating", true, true).clicked();
            if start {
                self.start_dictating();
            }
            start
        })
    }

    /// Leaves the onboarding for good: Settings closes and the real dash is
    /// waiting at the bottom of the screen.
    fn start_dictating(&mut self) {
        self.edit_config(|c| c.setup_done = true);
        self.close_settings();
    }
}

/// "Hold Ctrl + Super" or "Hold the dash at the bottom of your screen",
/// then `then`.
fn how_to_say(ui: &mut Ui, hold: bool, then: &str) {
    ui.label(egui::RichText::new("Hold").size(14.));
    if hold {
        key_cap(ui, "Ctrl");
        ui.label(muted("+").size(13.));
        key_cap(ui, "Super");
    } else {
        ui.label(egui::RichText::new("the dash at the bottom of your screen").size(14.));
    }
    ui.label(egui::RichText::new(then).size(14.));
}

/// The onboarding's buttons: tall pills that ease on hover and press in to
/// 97%. The primary one is filled with the accent, glows a little, and shows
/// a return key when Enter does the same thing.
fn pill_button(ui: &mut Ui, text: &str, primary: bool, enter: bool) -> egui::Response {
    const HEIGHT: f32 = 40.;
    const KEY: f32 = 20.;
    let color = if primary {
        theme::ACCENT_INK
    } else {
        theme::TEXT
    };
    let label = galley(ui.ctx(), text, 14., color, true);
    let key_width = if enter { KEY + 10. } else { 0. };
    let size = vec2(label.size().x + key_width + 40., HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), text));
    let ctx = ui.ctx();
    let hover = ctx.animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.15);
    let press = ctx.animate_bool_with_time(
        response.id.with("press"),
        response.is_pointer_button_down_on(),
        0.1,
    );
    let rect = Rect::from_center_size(rect.center(), rect.size() * (1. - 0.03 * press));
    let radius = rect.height() / 2.;
    let painter = ui.painter();
    if primary {
        let glow = egui::epaint::Shadow {
            offset: [0, 4],
            blur: 18,
            spread: 0,
            color: theme::ACCENT.gamma_multiply(0.25 + 0.2 * hover),
        };
        painter.add(glow.as_shape(rect, radius));
        let fill = theme::ACCENT.lerp_to_gamma(theme::ACCENT_TEXT, 0.14 * hover);
        painter.rect_filled(rect, radius, fill);
        // A hairline of light along the top edge gives the pill some depth.
        painter.rect_stroke(
            rect.shrink(0.5),
            radius,
            Stroke::new(1., Color32::WHITE.gamma_multiply(0.1)),
            egui::StrokeKind::Inside,
        );
    } else {
        painter.rect(
            rect,
            radius,
            theme::FIELD.gamma_multiply(0.5 + 0.5 * hover),
            Stroke::new(
                1.,
                theme::CARD_STROKE.lerp_to_gamma(theme::FIELD_HOVER, hover),
            ),
            egui::StrokeKind::Inside,
        );
    }
    let left = rect.center().x - (label.size().x + key_width) / 2.;
    let text_at = pos2(left, rect.center().y - label.size().y / 2.).round();
    painter.galley(text_at, label.clone(), color);
    if enter {
        // A small return key: a rounded cap with a painted ↵.
        let cap = Rect::from_center_size(
            pos2(left + label.size().x + 10. + KEY / 2., rect.center().y),
            vec2(KEY, KEY),
        );
        painter.rect_filled(cap, 5., Color32::WHITE.gamma_multiply(0.16));
        let stroke = Stroke::new(1.4, color.gamma_multiply(0.9));
        let c = cap.center();
        let (top, corner, tip) = (c + vec2(4., -4.), c + vec2(4., 2.), c + vec2(-4., 2.));
        painter.line_segment([top, corner], stroke);
        painter.line_segment([corner, tip], stroke);
        painter.line_segment([tip, tip + vec2(2.6, -2.6)], stroke);
        painter.line_segment([tip, tip + vec2(2.6, 2.6)], stroke);
    }
    focus_ring(ui, &response, 20);
    response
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
    if count >= length || ui.input(|i| i.key_pressed(egui::Key::Enter)) && count > 0 {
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
    let (title_at, line_at) = (center - vec2(0., 242.), center - vec2(0., 200.));
    if let Some((title, line)) = leaving
        && age < 0.15
    {
        let t = 1. - ease_out(age / 0.15);
        headline(ctx, "caption-out", title_at, title, t, 1.);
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
    let delay = if leaving.is_some() { 0.1 } else { 0. };
    let t = enter(age, delay, 0.35);
    // The key word's underline draws in once the title has landed.
    let mark = ease_in_out((age - delay - 0.3) / 0.45);
    headline(ctx, "caption", title_at, title, t, mark);
    let t = enter(age, delay + 0.05, 0.35);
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

/// A step's title: large regular-weight type with tight tracking, its key
/// words (between asterisks) in the accent colour over a highlighter stroke
/// that sweeps in as `mark` goes 0 to 1. Arrives like `arriving`.
fn headline(ctx: &egui::Context, id: &str, at: Pos2, title: &str, t: f32, mark: f32) {
    if t <= 0. {
        return;
    }
    const SIZE: f32 = 34.;
    let mut job = LayoutJob::default();
    // Character ranges of the key words, for their underlines.
    let mut keys = Vec::new();
    let mut chars = 0;
    for (index, part) in title.split('*').enumerate() {
        let key = index % 2 == 1;
        let count = part.chars().count();
        if key {
            keys.push(chars..chars + count);
        }
        chars += count;
        job.append(
            part,
            0.,
            egui::TextFormat {
                font_id: font(SIZE, false),
                color: if key { theme::ACCENT_TEXT } else { theme::TEXT },
                extra_letter_spacing: -SIZE * 0.03,
                ..Default::default()
            },
        );
    }
    job.wrap.max_width = f32::INFINITY;
    let galley = ctx.fonts_mut(|f| f.layout_job(job));
    let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::new(("onboarding-title", id)));
    let offset = vec2(0., (1. - t) * 10.);
    let scale = 0.96 + 0.04 * t;
    ctx.set_transform_layer(
        layer,
        TSTransform::new((at.round() + offset).to_vec2(), scale),
    );
    let mut painter = ctx.layer_painter(layer);
    painter.set_clip_rect(Rect::EVERYTHING);
    let origin = Align2::CENTER_CENTER
        .anchor_size(Pos2::ZERO, galley.size())
        .min
        .round();
    let alpha = t.min(1.);
    if mark > 0. {
        for key in &keys {
            let cursor = |i| galley.pos_from_cursor(egui::text::CCursor::new(i));
            let (start, end) = (cursor(key.start), cursor(key.end));
            // A highlighter stroke behind the word's lower half, not a
            // link-like underline.
            let width = (end.left() - start.left() + 8.) * mark;
            let height = start.height() * 0.36;
            let stroke = Rect::from_min_size(
                origin + vec2(start.left() - 4., start.bottom() - height - 4.),
                vec2(width, height),
            );
            painter.rect_filled(stroke, 4., theme::ACCENT.gamma_multiply(0.38 * alpha));
        }
    }
    painter.add(multiply(Shape::galley(origin, galley, theme::TEXT), alpha));
}

/// The stack of mock windows. The current job's window sits in front;
/// the ones to come wait behind it, each a little smaller and dimmer, and
/// finished ones slide away to the left.
fn deck(ui: &Ui, ob: &mut Onboarding, center: Pos2, now: f64, dt: f32) {
    let focus = ob.focus(now);
    let (from, to) = (ob.focus_from, ob.act.window());
    let exit = from + (to - from) * ob.exit(now);
    let mut order: Vec<(usize, f32)> = (0..WINDOWS)
        .map(|i| {
            let i = i as f32;
            // Windows finished by this act leave on the quicker exit clock.
            let leaving = to > from && (from..to).contains(&i);
            (i as usize, i - if leaving { exit } else { focus })
        })
        .collect();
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
            // A short slide and fade, not a fling across the screen.
            (vec2(d * 48., 0.), 1. + 0.04 * d, 1. + d, 0.)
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
        Act::Done | Act::Polish => true,
    }
}

/// One mock window's shapes, around its own centre.
fn window(ctx: &egui::Context, ob: &mut Onboarding, index: usize, now: f64, dt: f32) -> Vec<Shape> {
    let rect = Rect::from_center_size(Pos2::ZERO, WINDOW);
    let mut s = Vec::new();
    let (app, title) = match JOBS.get(index) {
        Some(job) => (job.app, job.title.to_owned()),
        None if index == JOBS.len() => ("Today", format!("Done at {}", ob.clock(now))),
        None => ("Notes", "Tonight".to_owned()),
    };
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
        galley(ctx, &title, 12., theme::MUTED, false),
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
        3 => summary(&mut s, ctx, ob, body, now),
        _ => polish(&mut s, ctx, ob, body, now),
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

/// Seconds since job `index` was finished; long ago for earlier jobs.
fn done_age(ob: &Onboarding, index: usize, now: f64) -> Option<f32> {
    match ob.act {
        Act::Job(current) if current == index => ob.done_at.map(|at| (now - at) as f32),
        _ if finished(ob, index) => Some(10.),
        _ => None,
    }
}

/// Text with its opacity scaled; other shapes take their colour's alpha.
fn multiply(mut shape: Shape, alpha: f32) -> Shape {
    if let Shape::Text(text) = &mut shape {
        text.opacity_factor *= alpha;
    }
    shape
}

/// The window's submit button in its bottom-right corner. On submit it
/// presses in, folds into a circle and draws a check, and one soft ring
/// leaves it.
/// `t` is seconds since the submit, if it happened.
fn action(s: &mut Vec<Shape>, ctx: &egui::Context, label: &str, t: Option<f32>, body: Rect) {
    let right = body.right_bottom() + vec2(0., -4.);
    let Some(t) = t else {
        let galley = galley(ctx, label, 13., theme::MUTED, true);
        let width = galley.size().x + 28.;
        let rect = Rect::from_min_size(right - vec2(width, 15.), vec2(width, 30.));
        s.push(Shape::Rect(egui::epaint::RectShape::new(
            rect,
            15,
            Color32::TRANSPARENT,
            Stroke::new(1., theme::CARD_STROKE),
            egui::StrokeKind::Inside,
        )));
        put(s, galley, rect.center(), Align2::CENTER_CENTER);
        return;
    };
    let galley = galley(ctx, label, 13., theme::ACCENT_INK, true);
    let full = galley.size().x + 28.;
    let fold = ease_in_out((t - 0.08) / 0.35);
    let width = egui::emath::lerp(full..=30., fold);
    // A quick press: in over 80 ms, back out as it folds.
    let press = 1. - 0.06 * (t / 0.08).min(1.) * (1. - fold);
    let center = right - vec2(width / 2., 0.);
    let rect = Rect::from_center_size(center, vec2(width, 30.) * press);
    s.push(Shape::rect_filled(rect, 15. * press, theme::ACCENT));
    let fade = 1. - ease_out(t / 0.15);
    if fade > 0. {
        let at = (center - galley.size() / 2.).round();
        s.push(multiply(Shape::galley(at, galley, theme::ACCENT_INK), fade));
    }
    // The check draws itself once the circle has formed.
    let draw = ease_out((t - 0.3) / 0.3);
    if draw > 0. {
        let points = [
            center + vec2(-5.5, 0.5),
            center + vec2(-1.5, 4.5),
            center + vec2(6., -4.),
        ];
        let first = points[0].distance(points[1]);
        let total = first + points[1].distance(points[2]);
        let reach = draw * total;
        let mut line = vec![points[0]];
        if reach <= first {
            line.push(points[0].lerp(points[1], reach / first));
        } else {
            line.push(points[1]);
            line.push(points[1].lerp(points[2], (reach - first) / (total - first)));
        }
        s.push(Shape::line(line, Stroke::new(2., theme::ACCENT_INK)));
    }
    let ring = (t - 0.3) / 0.6;
    if (0. ..1.).contains(&ring) {
        let e = ease_out(ring);
        s.push(Shape::circle_stroke(
            center,
            15. + 12. * e,
            Stroke::new(1.5, theme::ACCENT_TEXT.gamma_multiply(0.5 * (1. - e))),
        ));
    }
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
    if let Some(t) = done_age(ob, 0, now) {
        // Git answers once the check has drawn, a line at a time.
        let text = ob.texts[0].as_deref().unwrap_or(target);
        let output = [
            format!("[main 3f2a1c9] {text}"),
            " 1 file changed, 4 insertions(+), 1 deletion(-)".to_owned(),
        ];
        for (number, line) in output.iter().enumerate() {
            let alpha = ease_out((t - 0.35 - number as f32 * 0.1) / 0.25);
            if alpha > 0. {
                let at = pos2(body.left(), y + number as f32 * 20.);
                let line = mono(ctx, line, 13., theme::MUTED);
                s.push(multiply(Shape::galley(at, line, theme::MUTED), alpha));
            }
        }
    } else if let Some(started) = ob.typing_started {
        let secs = (now - started) as f32;
        let wpm = words_per_minute(ob.typed.chars().count(), secs);
        let errors = typos(target, &ob.typed);
        let plural = if errors == 1 { "" } else { "s" };
        let text = format!("{secs:.1} s  ·  {wpm:.0} wpm  ·  {errors} typo{plural}");
        put(
            s,
            mono(ctx, &text, 12., theme::MUTED),
            body.left_bottom() + vec2(0., -4.),
            Align2::LEFT_CENTER,
        );
    }
    action(s, ctx, JOBS[0].action, done_age(ob, 0, now), body);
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
        pos2(body.right(), body.bottom() - 36.),
    );
    // The box's edge lights up as the reply goes out, then settles.
    let glow = done_age(ob, 1, now).map_or(0., |t| 1. - ease_out(t / 0.8));
    let edge = theme::CARD_STROKE.lerp_to_gamma(theme::ACCENT_TEXT, glow);
    s.push(Shape::Rect(egui::epaint::RectShape::new(
        reply,
        8,
        theme::FIELD,
        Stroke::new(1., edge),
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
    action(s, ctx, JOBS[1].action, done_age(ob, 1, now), body);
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
    action(s, ctx, JOBS[2].action, done_age(ob, 2, now), body);
}

/// The last card: how much faster speaking was, as one big number, and the
/// time each job took, as bars that grow in once the card is in front.
fn summary(s: &mut Vec<Shape>, ctx: &egui::Context, ob: &Onboarding, body: Rect, now: f64) {
    let age = if ob.act == Act::Polish {
        10.
    } else if ob.act == Act::Done {
        (now - ob.act_since) as f32
    } else {
        0.
    };
    let said: Vec<f32> = ob.scores[1..].iter().flatten().map(|s| s.wpm).collect();
    let ratio = ob.scores[0]
        .filter(|_| !said.is_empty())
        .map(|typed| said.iter().sum::<f32>() / said.len() as f32 / typed.wpm.max(1.));
    // The number counts up from even while the card settles.
    let count = enter(age, 0.5, 0.9);
    let (big, line, note) = match ratio {
        Some(ratio) if ratio >= 1.05 => (
            format!("{:.1}×", 1. + (ratio - 1.) * count),
            "faster speaking than typing",
            format!(
                "An hour of typing is about {:.0} minutes of talking.",
                60. / ratio
            ),
        ),
        Some(_) => (
            "Even".to_owned(),
            "typing kept up this time",
            "Say each line in one breath and run it again.".to_owned(),
        ),
        None => ("–".to_owned(), "", String::new()),
    };
    put(
        s,
        galley(ctx, &big, 56., theme::TEXT, true),
        body.left_top() + vec2(0., -4.),
        Align2::LEFT_TOP,
    );
    put(
        s,
        galley(ctx, line, 14., theme::ACCENT_TEXT, true),
        body.left_top() + vec2(2., 70.),
        Align2::LEFT_TOP,
    );
    let mut job = LayoutJob::simple(note, FontId::proportional(13.), theme::MUTED, 210.);
    job.wrap.max_width = 210.;
    let note = ctx.fonts_mut(|f| f.layout_job(job));
    put(s, note, body.left_top() + vec2(2., 100.), Align2::LEFT_TOP);
    // Speed per job, in words per minute so lines of different lengths
    // compare fairly.
    let left = body.left() + 270.;
    s.push(Shape::line_segment(
        [
            pos2(left - 26., body.top()),
            pos2(left - 26., body.bottom()),
        ],
        Stroke::new(1., theme::CARD_STROKE),
    ));
    let fastest = ob.scores.iter().flatten().map(|s| s.wpm).fold(1., f32::max);
    let track = body.right() - left - 56.;
    for (index, job) in JOBS.iter().enumerate() {
        let y = body.top() + index as f32 * 58.;
        let (how, color) = if index == 0 {
            ("typed", theme::MUTED)
        } else {
            ("said", theme::ACCENT_TEXT)
        };
        put(
            s,
            galley(ctx, job.name, 13., theme::TEXT, false),
            pos2(left, y),
            Align2::LEFT_TOP,
        );
        let Some(score) = ob.scores[index] else {
            continue;
        };
        let detail = format!("{how} in {:.1} s", score.secs);
        put(
            s,
            galley(ctx, &detail, 12., theme::MUTED, false),
            pos2(body.right(), y + 1.),
            Align2::RIGHT_TOP,
        );
        // Bars grow one after another, eased in and out as they move on screen.
        let grow = ease_in_out((age - 0.6 - index as f32 * 0.12) / 0.7);
        let width = (track * score.wpm / fastest * grow).max(8.);
        let bar = Rect::from_min_size(pos2(left, y + 24.), vec2(width, 8.));
        s.push(Shape::rect_filled(bar, 4., color));
        let secs = galley(
            ctx,
            &format!("{:.0} wpm", score.wpm * grow),
            12.,
            theme::MUTED,
            false,
        );
        put(
            s,
            secs,
            pos2(bar.right() + 8., bar.center().y),
            Align2::LEFT_CENTER,
        );
    }
}

/// The Polish demo: a rambling line as dictated, then filler words fade out
/// and the sentence closes up around them, and the Polish button checks.
fn polish(s: &mut Vec<Shape>, ctx: &egui::Context, ob: &Onboarding, body: Rect, now: f64) {
    // Seconds since the polished text arrived.
    let age = ob.polished.as_ref().map(|(_, at)| (now - at) as f32);
    let selected = if ob.act == Act::Polish {
        ob.selected(now)
    } else {
        0.
    };
    let label = match (age, ob.polishing.is_some()) {
        (Some(age), _) if age > 0.6 => "After Polish",
        (_, true) => "Polishing…",
        _ if selected >= 1. => "Selected",
        _ => "A rough draft",
    };
    put(
        s,
        galley(ctx, label, 12., theme::MUTED, true),
        body.left_top(),
        Align2::LEFT_TOP,
    );
    let at = body.left_top() + vec2(0., 30.);
    let draft = paragraph(ctx, ROUGH, 17., theme::TEXT, body.width());
    // The highlight, dragged across the draft, clears as the text changes.
    let clear = 1. - ease_out(age.unwrap_or(0.) / 0.2);
    if selected > 0. && clear > 0. {
        let rows: Vec<Rect> = draft
            .rows
            .iter()
            .map(|row| row.rect().translate(at.to_vec2()).expand2(vec2(2., 1.)))
            .collect();
        // Rows fill one after another, like a drag across wrapped text.
        let mut left = rows.iter().map(Rect::width).sum::<f32>() * selected;
        for rect in rows {
            let take = left.min(rect.width());
            left -= take;
            if take <= 0. {
                break;
            }
            let lit = Rect::from_min_size(rect.min, vec2(take, rect.height()));
            s.push(Shape::rect_filled(
                lit,
                3.,
                theme::ACCENT.gamma_multiply(0.45 * clear),
            ));
            if left > 0. {
                continue;
            }
            // The I-beam rides the drag's head, then fades.
            let since = (now - ob.act_since) as f32 - SELECT_FROM - SELECT_SECS;
            let fade = 1. - ease_out(since / 0.4);
            if fade > 0. {
                let x = lit.right();
                let stroke = Stroke::new(1.5, theme::TEXT.gamma_multiply(fade));
                let (top, bottom) = (lit.top() - 2., lit.bottom() + 2.);
                s.push(Shape::line_segment([pos2(x, top), pos2(x, bottom)], stroke));
                for y in [top, bottom] {
                    s.push(Shape::line_segment(
                        [pos2(x - 3., y), pos2(x + 3., y)],
                        stroke,
                    ));
                }
            }
        }
    }
    match &ob.polished {
        Some((text, _)) if text == SMOOTH => word_by_word(s, ctx, at, age.unwrap_or(0.)),
        polished => {
            // The polished text crossfades over the draft.
            let shimmer = if ob.polishing.is_some() {
                0.55 + 0.45 * ((now * 4.).cos() * 0.5 + 0.5) as f32
            } else {
                1.
            };
            let t = age.unwrap_or(0.);
            let out = if polished.is_some() {
                1. - ease_out(t / 0.2)
            } else {
                1.
            };
            if out > 0. {
                s.push(multiply(
                    Shape::galley(at, draft, theme::TEXT),
                    out * shimmer,
                ));
            }
            if let Some((text, _)) = polished {
                let fade = ease_out((t - 0.15) / 0.35);
                if fade > 0. {
                    let g = paragraph(ctx, text, 17., theme::TEXT, body.width());
                    let rise = vec2(0., (1. - fade) * 8.);
                    s.push(multiply(Shape::galley(at + rise, g, theme::TEXT), fade));
                }
            }
        }
    }
    let (note, color) = match &ob.polish_note {
        Some(note) => (note.as_str(), theme::WARN),
        None => (
            "Polish runs a local Ollama model, so nothing leaves your computer. Super + R \
             works on highlighted text in any app.",
            theme::MUTED,
        ),
    };
    put(
        s,
        paragraph(ctx, note, 13., color, body.width()),
        pos2(body.left(), body.bottom() - 2.),
        Align2::LEFT_BOTTOM,
    );
}

/// Wrapped text, cut to four lines.
fn paragraph(
    ctx: &egui::Context,
    text: &str,
    size: f32,
    color: Color32,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::simple(text.to_owned(), FontId::proportional(size), color, width);
    job.wrap.max_rows = 4;
    ctx.fonts_mut(|f| f.layout_job(job))
}

/// The example polished on screen: fillers warm to amber, then fade while the
/// gaps close, one after another.
fn word_by_word(s: &mut Vec<Shape>, ctx: &egui::Context, at: Pos2, age: f32) {
    // Each word of `ROUGH`, and what Polish makes of it; None drops it.
    const WORDS: [(&str, Option<&str>); 17] = [
        ("So", None),
        ("um,", None),
        ("I", Some("I")),
        ("think", Some("think")),
        ("we", Some("we")),
        ("should,", Some("should")),
        ("like,", None),
        ("merge", Some("merge")),
        ("the", Some("the")),
        ("crash", Some("crash")),
        ("fix", Some("fix")),
        ("tonight", Some("tonight")),
        ("and,", Some("and")),
        ("uh,", None),
        ("tell", Some("tell")),
        ("the", Some("the")),
        ("team.", Some("team.")),
    ];
    let mark = enter(age, 0., 0.25);
    let size = 17.;
    let space = galley(ctx, " ", size, theme::TEXT, false).size().x;
    let mut x = at.x;
    let mut dropped = 0;
    for (said, polished) in WORDS {
        let before = galley(ctx, said, size, theme::TEXT, false);
        // Each changed word fades out first; its gap closes once it is gone.
        let (start, color) = match polished {
            None => {
                dropped += 1;
                let start = 0.4 + dropped as f32 * 0.08;
                (start, theme::MUTED.lerp_to_gamma(theme::WARN, mark))
            }
            Some(_) => (0.4, theme::TEXT),
        };
        let fade = 1. - ease_out((age - start) / 0.2);
        let close = ease_in_out((age - start - 0.15) / 0.45);
        let after = polished.map(|word| galley(ctx, word, size, theme::TEXT, false));
        let width_after = after.as_ref().map_or(-space, |g| g.size().x);
        let width = egui::emath::lerp(before.size().x..=width_after, close);
        let word_at = pos2(x, at.y);
        match (&after, said == polished.unwrap_or("")) {
            // Unchanged words just slide along.
            (Some(_), true) => s.push(Shape::galley(word_at, before, theme::TEXT)),
            _ => {
                if fade > 0. {
                    let before = galley(ctx, said, size, color, false);
                    s.push(multiply(Shape::galley(word_at, before, color), fade));
                }
                // A reworded word crossfades in place.
                if let Some(after) = after
                    && fade < 1.
                {
                    s.push(multiply(
                        Shape::galley(word_at, after, theme::TEXT),
                        1. - fade,
                    ));
                }
            }
        }
        x += width + space;
    }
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
