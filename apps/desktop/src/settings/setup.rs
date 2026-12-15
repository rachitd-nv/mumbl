//! First-run setup. Each check ticks itself from live state rather than a saved
//! step: the microphone is heard, the speech model is installed, and a first
//! dictation lands. The practice compares what Mumbl heard with a sentence the
//! person read, and turns the words it missed into vocabulary.

use super::*;
use egui::{RichText, Ui};

const SAMPLE: &str = "Mumbl turns my voice into text, right here on my desktop.";

pub(crate) struct Setup {
    pub(super) microphone: Option<mumbl_audio::Recorder>,
    pub(super) microphone_error: Option<String>,
    pub(super) heard: bool,
    pub(super) download_started: bool,
    pub(super) sample: String,
    pub(super) practice: String,
    /// History revision when setup opened; any later entry is the practice take.
    pub(super) since: u64,
}

impl Setup {
    fn new(shared: &crate::session::Shared) -> Self {
        Self {
            microphone: None,
            microphone_error: None,
            heard: false,
            download_started: false,
            sample: SAMPLE.into(),
            practice: String::new(),
            since: shared.history_revision.load(Ordering::SeqCst),
        }
    }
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

fn step_heading(ui: &mut Ui, number: &str, title: &str, done: bool) {
    ui.horizontal(|ui| {
        if done {
            status_mark(ui, true);
        } else {
            chip(ui, number, theme::MUTED);
        }
        ui.label(
            RichText::new(title)
                .size(15.)
                .family(crate::fonts::semibold()),
        );
    });
    ui.add_space(8.);
}

impl MumblApp {
    pub(super) fn settings_setup(&mut self, ui: &mut Ui, phase: SessionPhase) {
        let mut setup = self
            .settings_cache
            .setup
            .take()
            .unwrap_or_else(|| Setup::new(&self.shared));
        ui.label(
            muted("Three quick checks, then you are dictating. Each one ticks itself off.")
                .size(13.),
        );
        ui.add_space(20.);
        self.setup_microphone(ui, &mut setup, phase);
        ui.add_space(24.);
        let model_ready = self.setup_model(ui, &mut setup, phase);
        ui.add_space(24.);
        let practiced = self.setup_practice(ui, &mut setup, model_ready);
        ui.add_space(24.);
        ui.horizontal(|ui| {
            let all = setup.heard && model_ready && practiced;
            let finish = if all {
                primary_button(ui, "Finish", true)
            } else {
                quiet_button(ui, "Skip for now")
            };
            if finish.clicked() {
                self.edit_config(|c| c.setup_done = true);
                self.navigate(SettingsPage::Dictation);
            }
            if !all {
                ui.label(muted("You can run setup again from Diagnostics.").size(12.));
            }
        });
        // `navigate` clears setup, which stops the microphone test.
        if self.settings_page == SettingsPage::Setup {
            self.settings_cache.setup = Some(setup);
        }
    }

    fn setup_microphone(&mut self, ui: &mut Ui, setup: &mut Setup, phase: SessionPhase) {
        if phase_busy(phase) {
            setup.microphone = None;
        }
        if setup
            .microphone
            .as_ref()
            .is_some_and(mumbl_audio::Recorder::heard_speech)
        {
            setup.heard = true;
            setup.microphone = None;
        }
        step_heading(ui, "1", "Hear you", setup.heard);
        group(ui, |ui| {
            self.microphone_row(ui);
            rule(ui);
            let detail = match (&setup.microphone, &setup.microphone_error) {
                _ if setup.heard => "Mumbl heard you.".to_owned(),
                (Some(_), _) => "Say a few words at your normal volume…".to_owned(),
                (None, Some(error)) => error.clone(),
                (None, None) => "Speak for a moment to check the level.".to_owned(),
            };
            row(
                ui,
                Some(Icon::Mic),
                "Microphone check",
                &detail,
                96.,
                |ui| {
                    let testing = setup.microphone.is_some();
                    let label = if testing { "Stop" } else { "Test" };
                    if quiet_button(ui, label).clicked() {
                        if testing {
                            setup.microphone = None;
                        } else {
                            let source = lock(&self.shared.config).microphone.clone();
                            match mumbl_audio::Recorder::start(source.as_deref()) {
                                Ok(recorder) => {
                                    setup.microphone = Some(recorder);
                                    setup.microphone_error = None;
                                }
                                Err(error) => {
                                    setup.microphone_error =
                                        Some(format!("Could not open the microphone. {error:#}"));
                                }
                            }
                        }
                    }
                },
            );
            if let Some(recorder) = &setup.microphone {
                let (bar, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 6.),
                    egui::Sense::hover(),
                );
                ui.painter().rect_filled(bar, 3., theme::FIELD);
                let mut level = bar;
                level.set_width(bar.width() * recorder.loudness());
                ui.painter().rect_filled(level, 3., theme::ACCENT_TEXT);
                ui.add_space(10.);
                ui.ctx().request_repaint_after(Duration::from_millis(66));
            }
        });
    }

    fn setup_model(&mut self, ui: &mut Ui, setup: &mut Setup, phase: SessionPhase) -> bool {
        let model = lock(&self.shared.config).model.clone();
        let state = self.settings_cache.models().availability(&model, &model);
        // Start the download as soon as setup sees it is missing, so it runs
        // while the person checks the microphone.
        if state == Availability::Missing
            && !setup.download_started
            && self.settings_cache.target.is_none()
            && !phase_busy(phase)
            && let Some(profile) = mumbl_asr::MODEL_PROFILES.iter().find(|p| p.name == model)
        {
            setup.download_started = true;
            self.request_model(profile.name, model::Action::Install);
        }
        let ready = state == Availability::Selected
            && !self.shared.model_load_failed.load(Ordering::SeqCst);
        step_heading(ui, "2", "Speech model", ready);
        group(ui, |ui| self.model_summary(ui));
        ready
    }

    fn setup_practice(&mut self, ui: &mut Ui, setup: &mut Setup, model_ready: bool) -> bool {
        let take = (self.shared.history_revision.load(Ordering::SeqCst) > setup.since)
            .then(|| lock(&self.shared.history).last().map(|e| e.text.clone()))
            .flatten();
        step_heading(ui, "3", "First words", take.is_some());
        let hold = self.shared.push_to_talk_ready.load(Ordering::SeqCst);
        group(ui, |ui| {
            let hint = if hold {
                "Or hold the dash at the bottom of the screen."
            } else {
                "Keyboard access is unavailable, so hold the dash instead."
            };
            row(
                ui,
                Some(Icon::Keyboard),
                "Hold to dictate",
                hint,
                120.,
                |ui| {
                    if hold {
                        ui.spacing_mut().item_spacing.x = 5.;
                        key_cap(ui, "Ctrl");
                        ui.label(muted("+").size(12.));
                        key_cap(ui, "Super");
                    } else {
                        ui.label("Hold the dash");
                    }
                },
            );
            rule(ui);
            ui.add_space(12.);
            ui.label(muted("Read this aloud. Swap in names you often say.").size(12.));
            ui.add(
                egui::TextEdit::singleline(&mut setup.sample)
                    .id(egui::Id::new("setup-sample"))
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(10, 8)),
            );
            ui.add_space(8.);
            ui.label(
                muted("Click the box below, hold the shortcut while you read, then release.")
                    .size(12.),
            );
            ui.add_enabled(
                model_ready,
                egui::TextEdit::multiline(&mut setup.practice)
                    .id(egui::Id::new("setup-practice"))
                    .hint_text(if model_ready {
                        "Your words land here"
                    } else {
                        "Waiting for the speech model…"
                    })
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(10, 8)),
            );
            if !self.shared.automatic_paste_allowed()
                || self
                    .settings_cache
                    .desktop()
                    .report
                    .as_ref()
                    .is_some_and(|r| r.automatic_delivery.is_none())
            {
                ui.add_space(6.);
                ui.label(
                    muted("Automatic paste is unavailable here, so this box stays empty. Mumbl still compares what it heard.")
                        .size(12.),
                );
            }
            ui.add_space(12.);
            if let Some(heard) = &take {
                self.setup_comparison(ui, &setup.sample, heard);
                ui.add_space(12.);
            }
        });
        take.is_some()
    }

    fn setup_comparison(&mut self, ui: &mut Ui, sample: &str, heard: &str) {
        let words = compare_words(sample, heard);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            for (word, ok) in &words {
                let text = RichText::new(word).size(14.);
                ui.label(if *ok {
                    text.color(theme::TEXT)
                } else {
                    text.color(theme::WARN).underline()
                });
            }
        });
        ui.add_space(6.);
        let missed: Vec<&str> = words
            .iter()
            .filter(|(_, ok)| !ok)
            .map(|(word, _)| term(word))
            .collect();
        if missed.is_empty() {
            ui.label(RichText::new("Every word came through.").color(theme::ACCENT_TEXT));
            return;
        }
        ui.add(egui::Label::new(muted(format!("Heard: {}", heard.trim())).size(12.)).wrap());
        ui.label(muted("Add any names or terms it missed to your vocabulary:").size(12.));
        ui.add_space(6.);
        let vocabulary = lock(&self.shared.config).vocabulary.clone();
        ui.horizontal_wrapped(|ui| {
            for word in missed {
                if vocabulary.iter().any(|v| v.eq_ignore_ascii_case(word)) {
                    chip(ui, &format!("{word} added"), theme::ACCENT_TEXT);
                } else if quiet_button(ui, &format!("+ {word}")).clicked() {
                    let word = word.to_owned();
                    self.edit_config(|c| c.vocabulary.push(word));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::compare_words;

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
}
