use super::*;
use crate::diff::{DiffKind, DiffSpan, diff_texts};
use crate::history::{self, HistoryEntry};
use egui::{Align, Color32, FontId, Layout, TextFormat, Ui};
use mumbl_core::{AppStyle, TransformMode};
use std::sync::{Arc, atomic::AtomicBool};

const CONFIRM: Duration = Duration::from_secs(4);

/// A dark popup menu under one of a History entry's icon buttons.
fn entry_menu<'a>(ui: &Ui, trigger: &'a egui::Response) -> egui::Popup<'a> {
    egui::Popup::menu(trigger)
        .style(|style: &mut egui::Style| {
            apply_settings_style(style);
            style.spacing.button_padding = egui::vec2(10., 6.);
            style.visuals.selection.bg_fill = theme::ACCENT.gamma_multiply(0.22);
        })
        .frame(
            egui::Frame::popup(&ui.ctx().style_of(egui::Theme::Dark))
                .stroke(egui::Stroke::new(1., theme::FIELD_HOVER))
                .fill(theme::CARD)
                .inner_margin(7)
                .corner_radius(9),
        )
}

impl MumblApp {
    pub(super) fn settings_history(&mut self, ui: &mut Ui) {
        let mut keep = lock(&self.shared.config).keep_history;
        group(ui, |ui| {
            let warning = if keep {
                "Save up to 500 transcripts on this device. Turning this off clears all of History, including saved copies."
            } else {
                "New transcripts disappear when you quit."
            };
            if switch_row(ui, "Keep transcripts after quitting", warning, &mut keep) {
                self.history_clear_armed = None;
                self.set_retention(keep);
            }
            if keep {
                rule(ui);
                let mut keep_for = lock(&self.shared.config).history_keep_for;
                control_row(
                    ui,
                    "Keep for",
                    "Older transcripts are deleted.",
                    120.,
                    |ui| {
                        let response = value_button(ui, "Keep for", keep_for.label(), Icon::Down);
                        let before = keep_for;
                        dictation::picker(
                            &response,
                            150.,
                            &mut keep_for,
                            mumbl_core::HistoryKeepFor::ALL.map(|k| (k, k.label())),
                        );
                        if keep_for != before && self.edit_config(|c| c.history_keep_for = keep_for)
                        {
                            self.history_clear_armed = None;
                            if let Err(error) = self.shared.prune_history() {
                                self.shared.set_error(format!(
                                    "Could not delete old transcripts. {error:#}"
                                ));
                            }
                        }
                    },
                );
            }
        });
        if self.settings_cache.retry_clear {
            ui.add_space(8.);
            ui.label(
                egui::RichText::new(
                    "Saved copies may remain on this device. Use Clear all to retry deletion.",
                )
                .size(12.)
                .color(theme::WARN),
            );
        }
        ui.add_space(18.);
        let (count, revision) = {
            let entries = lock(&self.shared.history);
            (
                entries.len(),
                self.shared.history_revision.load(Ordering::SeqCst),
            )
        };
        self.history_clear_armed = self
            .history_clear_armed
            .filter(|(at, target)| *target == revision && at.elapsed() < CONFIRM);
        let armed = self.history_clear_armed.is_some();
        let mut clear = false;
        ui.horizontal(|ui| {
            let label = if count == 1 {
                "1 transcript".into()
            } else {
                format!("{count} transcripts")
            };
            ui.label(muted(label).size(14.).family(crate::fonts::semibold()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let text = if armed {
                    egui::RichText::new("Confirm clear").color(theme::DANGER)
                } else {
                    muted("Clear all…")
                };
                let response = ui.add_enabled(
                    count > 0 || self.settings_cache.retry_clear || self.shared.expired_on_disk(),
                    egui::Button::new(text.size(13.)).frame(false),
                );
                focus_ring(ui, &response, 5);
                clear = response.clicked();
            });
        });
        if clear {
            if armed {
                self.clear_transcripts(Some(revision));
                return;
            }
            self.history_clear_armed = Some((Instant::now(), revision));
        }
        if let Some((since, _)) = self.history_clear_armed {
            ui.ctx()
                .request_repaint_after(CONFIRM.saturating_sub(since.elapsed()));
            let message = match count {
                0 => "Delete saved copies from this device?".to_owned(),
                1 if !keep => "Clear 1 transcript from this session?".to_owned(),
                n if !keep => format!("Clear all {n} transcripts from this session?"),
                1 => "Clear 1 transcript from History, including any saved copy?".to_owned(),
                n => format!("Clear all {n} transcripts from History, including saved copies?"),
            };
            ui.add(
                egui::Label::new(egui::RichText::new(message).color(theme::DANGER).size(13.))
                    .wrap(),
            );
            ui.add_space(8.);
        }
        if count == 0 {
            ui.add_space(12.);
            card(ui, |ui| {
                ui.label("No transcripts yet");
                ui.label(
                    muted("After you dictate, your latest text will appear here for copying.")
                        .size(12.),
                );
            });
            return;
        }
        ui.add_space(8.);
        egui::Frame::new()
            .fill(theme::FIELD)
            .corner_radius(6)
            .inner_margin(egui::Margin {
                left: 10,
                ..egui::Margin::same(3)
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (icon, _) =
                        ui.allocate_exact_size(egui::vec2(16., 16.), egui::Sense::hover());
                    icons::draw(ui.painter(), icon.center(), Icon::Search, theme::MUTED);
                    let show_clear = !self.history_query.is_empty();
                    let mut width = ui.available_width();
                    if show_clear {
                        width -= ICON_BUTTON_SIZE + ui.spacing().item_spacing.x;
                    }
                    let search = ui.add(
                        egui::TextEdit::singleline(&mut self.history_query)
                            .id(egui::Id::new("settings-history-search"))
                            .frame(egui::Frame::NONE)
                            .hint_text("Search transcripts")
                            .desired_width(width),
                    );
                    let clear =
                        show_clear && icon_button(ui, Icon::Close, "Clear search").clicked();
                    if clear {
                        self.history_query.clear();
                        search.request_focus();
                    }
                    if search.changed() || clear {
                        self.history_limit = crate::overlay::HISTORY_PAGE;
                    }
                });
            });
        let query = self.history_query.trim().to_lowercase();
        let (visible, total) = {
            let entries = lock(&self.shared.history);
            let mut matches = entries
                .iter()
                .rev()
                .filter(|e| query.is_empty() || e.matches(&query));
            let visible: Vec<_> = matches.by_ref().take(self.history_limit).cloned().collect();
            let total = visible.len() + matches.count();
            (visible, total)
        };
        if total == 0 {
            ui.add_space(18.);
            ui.label(muted("No transcripts match your search."));
            return;
        }
        let now = if cfg!(test) {
            1_735_732_800_000
        } else {
            history::now_ms()
        };
        for entries in visible.chunk_by(|a, b| history::day_key(a.at) == history::day_key(b.at)) {
            ui.add_space(18.);
            section(ui, &history::day_label(entries[0].at, now));
            group(ui, |ui| {
                for (index, entry) in entries.iter().enumerate() {
                    if index > 0 {
                        rule(ui);
                    }
                    ui.push_id((self.settings_cache.history_epoch, entry.at), |ui| {
                        self.history_entry(ui, entry, keep)
                    });
                }
            });
        }
        if total > visible.len() {
            ui.add_space(12.);
            if quiet_button(ui, &format!("Show older ({})", total - visible.len())).clicked() {
                self.history_limit += crate::overlay::HISTORY_PAGE;
            }
        }
    }

    pub(super) fn set_retention(&mut self, keep: bool) {
        let result = self.shared.update_config(|c| c.keep_history = keep);
        if !keep {
            self.clear_transcripts(None);
        }
        if let Err(error) = result {
            self.shared
                .set_error(format!("Could not save transcript preferences. {error:#}"));
        }
    }

    fn delete_entry(&mut self, entry: &HistoryEntry) {
        self.history_clear_armed = None;
        if let Err(error) = self.shared.delete_history_entry(entry) {
            self.shared
                .set_error(format!("Could not delete the transcript. {error:#}"));
            return;
        }
        let at = entry.at;
        if self
            .history_rewrite_job
            .as_ref()
            .is_some_and(|job| job.at == at)
        {
            self.history_rewrite_job = None;
        }
        if self
            .pending_history_rewrite
            .as_ref()
            .is_some_and(|(pending, ..)| *pending == at)
        {
            self.pending_history_rewrite = None;
        }
    }

    fn clear_transcripts(&mut self, expected: Option<u64>) {
        self.history_clear_armed = None;
        // Cancel any in-flight or queued History rewrite before clearing so
        // stale output can never be copied after the user cleared History.
        self.history_rewrite_job = None;
        self.pending_history_rewrite = None;
        if let Err(error) = self.shared.clear_history(expected) {
            self.settings_cache.retry_clear = true;
            self.shared
                .set_error(format!("Could not clear History. {error:#}"));
            return;
        }
        self.settings_cache.retry_clear = false;
        self.settings_cache.history_epoch += 1;
        self.history_query.clear();
        self.history_limit = crate::overlay::HISTORY_PAGE;
    }

    fn history_entry(&mut self, ui: &mut Ui, entry: &HistoryEntry, keep: bool) {
        ui.add_space(6.);
        ui.horizontal(|ui| {
            let mut meta = history::time_label(entry.at);
            if let Some(app) = &entry.app {
                meta.push_str(&format!("  ·  {app}"));
            }
            if let Some(model) = entry
                .model
                .as_ref()
                .filter(|_| entry.matches_model(&self.history_query.trim().to_lowercase()))
            {
                meta.push_str(&format!("  ·  {model}"));
            }
            if entry.raw_take {
                meta.push_str("  ·  Raw");
            }
            if keep && entry.memory_only {
                meta.push_str("  ·  Session only");
            }
            let actions_width = ICON_BUTTON_SIZE * 3. + ui.spacing().item_spacing.x * 3.;
            ui.allocate_ui_with_layout(
                egui::vec2(
                    (ui.available_width() - actions_width).max(60.),
                    ICON_BUTTON_SIZE,
                ),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(egui::Label::new(muted(meta).size(12.)).wrap());
                },
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // Keep the primary Copy button first so keyboard Tab reaches it first.
                let target = feedback::Copied::History {
                    at: entry.at,
                    epoch: self.settings_cache.history_epoch,
                };
                self.copy_button(ui, "Copy transcript", &entry.text, target);
                self.history_rewrite_menu(ui, entry);
                let more = icon_button(ui, Icon::More, "More actions");
                entry_menu(ui, &more).show(|ui| {
                    // Before device discovery fills the cache, use the folder delete uses.
                    let snippets = Some(self.settings_cache.desktop().snippets.clone())
                        .filter(|dir| !dir.as_os_str().is_empty())
                        .unwrap_or_else(mumbl_platform::snippets_dir);
                    let audio = entry.audio_in(&snippets).filter(|path| path.is_file());
                    ui.set_width(if audio.is_some() { 220. } else { 160. });
                    if let Some(audio) = &audio {
                        for (label, play) in
                            [("Play recording", true), ("Copy recording path", false)]
                        {
                            let item = ui.add(
                                egui::Button::selectable(
                                    false,
                                    egui::RichText::new(label).size(13.),
                                )
                                .corner_radius(5)
                                .min_size(egui::vec2(ui.available_width(), 28.)),
                            );
                            focus_ring(ui, &item, 5);
                            if item.clicked() {
                                if play {
                                    self.open_audio_path(audio);
                                } else {
                                    self.copy_in_settings(
                                        audio.display().to_string(),
                                        feedback::Copied::Path,
                                    );
                                }
                                ui.close();
                            }
                        }
                    }
                    let delete = ui.add(
                        egui::Button::selectable(
                            false,
                            egui::RichText::new(if audio.is_some() {
                                "Delete transcript and recording"
                            } else {
                                "Delete transcript"
                            })
                            .size(13.)
                            .color(theme::DANGER),
                        )
                        .corner_radius(5)
                        .min_size(egui::vec2(ui.available_width(), 28.)),
                    );
                    focus_ring(ui, &delete, 5);
                    if delete.clicked() {
                        self.delete_entry(entry);
                        ui.close();
                    }
                });
            });
        });
        let display_text = entry.text.trim();
        ui.add(egui::Label::new(display_text).wrap().selectable(true));
        if !entry.raw.is_empty() && entry.raw != display_text {
            egui::CollapsingHeader::new(muted("Compare raw & final").size(12.))
                .icon(|ui, openness, response| {
                    let icon = if openness > 0.5 {
                        Icon::Down
                    } else {
                        Icon::Chevron
                    };
                    icons::draw(ui.painter(), response.rect.center(), icon, theme::MUTED);
                })
                .show_unindented(ui, |ui| {
                    show_raw_final_diff(ui, &entry.raw, display_text);
                });
        }
        ui.add_space(12.);
    }

    fn history_rewrite_menu(&mut self, ui: &mut Ui, entry: &HistoryEntry) {
        let epoch = self.settings_cache.history_epoch;
        let rewrite_target = feedback::Copied::HistoryRewrite {
            at: entry.at,
            epoch,
        };
        let rewriting_this = self
            .history_rewrite_job
            .as_ref()
            .is_some_and(|job| job.at == entry.at && job.epoch == epoch);
        if rewriting_this {
            let (rect, _) =
                ui.allocate_exact_size(egui::Vec2::splat(ICON_BUTTON_SIZE), egui::Sense::hover());
            ui.put(rect, egui::Spinner::new().size(15.));
            return;
        }
        let icon = if self.settings_cache.recently_copied(rewrite_target) {
            Icon::Copied
        } else {
            Icon::Sparkle
        };
        let trigger = icon_button(ui, icon, "Copy rewritten…");
        let popup = entry_menu(ui, &trigger).width(214.);
        popup.show(|ui| {
            ui.set_width(200.);
            ui.spacing_mut().item_spacing.y = 3.;
            ui.label(muted("Copy rewritten (keeps original)").size(11.5));
            let config = lock(&self.shared.config).clone();
            for style in AppStyle::ALL {
                let button = ui.add(
                    egui::Button::selectable(
                        false,
                        egui::RichText::new(format!("Copy as {}", style.label())).size(13.),
                    )
                    .corner_radius(5)
                    .min_size(egui::vec2(ui.available_width(), 28.)),
                );
                focus_ring(ui, &button, 5);
                if button.clicked() {
                    let rewritten = rewrite_history_by_style(entry, &config, style);
                    let clear_epoch = self.shared.history_clear_epoch.load(Ordering::SeqCst);
                    self.copy_in_settings_checked(rewritten, rewrite_target, Some(clear_epoch));
                    ui.close();
                    return;
                }
            }
            hairline(ui);
            let ollama_ready = config.transforms.enabled
                && !config.transforms.model.trim().is_empty()
                && self.history_rewrite_job.is_none();
            ui.add_enabled_ui(ollama_ready, |ui| {
                for mode in [TransformMode::Polish, TransformMode::PromptEngineer] {
                    let button = ui.add(
                        egui::Button::selectable(
                            false,
                            egui::RichText::new(format!("Copy as {}", mode.label())).size(13.),
                        )
                        .corner_radius(5)
                        .min_size(egui::vec2(ui.available_width(), 28.)),
                    );
                    focus_ring(ui, &button, 5);
                    if button.clicked() {
                        self.start_history_ollama_rewrite(ui.ctx(), entry, mode);
                        ui.close();
                        return;
                    }
                }
            });
            if !config.transforms.enabled || config.transforms.model.trim().is_empty() {
                ui.add(
                    egui::Label::new(
                        muted("Enable Transforms and choose a local Ollama model for AI rewrites.")
                            .size(11.5),
                    )
                    .wrap(),
                );
            }
        });
    }

    pub(super) fn start_history_ollama_rewrite(
        &mut self,
        ctx: &egui::Context,
        entry: &HistoryEntry,
        mode: TransformMode,
    ) {
        if self.history_rewrite_job.is_some() {
            return;
        }
        let config = lock(&self.shared.config).clone();
        let style = mumbl_core::style_for(&config.app_profiles, entry.app.as_deref());
        let base = rewrite_history_by_style(entry, &config, style);
        let mut transform_config = config.transforms;
        transform_config.mode = mode;
        let ctx = ctx.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let at = entry.at;
        let epoch = self.settings_cache.history_epoch;
        thread::spawn(move || {
            let result = crate::transforms::transform(&transform_config, &base, || {
                !worker_cancelled.load(Ordering::SeqCst)
            });
            ctx.request_repaint();
            let _ = sender.send(result);
        });
        self.history_rewrite_job = Some(crate::transforms::HistoryRewriteJob {
            at,
            epoch,
            clear_epoch: self.shared.history_clear_epoch.load(Ordering::SeqCst),
            receiver,
            cancelled,
        });
    }

    pub(super) fn poll_history_rewrite(&mut self, ctx: &egui::Context) {
        // The clear epoch from the rewrite's start: a transcript deleted or
        // expired meanwhile is never copied.
        if let Some((at, epoch, clear_epoch, text)) = self.pending_history_rewrite.take()
            && epoch == self.settings_cache.history_epoch
        {
            if self.settings_cache.pending_copy.is_none() {
                self.copy_in_settings_checked(
                    text,
                    feedback::Copied::HistoryRewrite { at, epoch },
                    Some(clear_epoch),
                );
            } else {
                self.pending_history_rewrite = Some((at, epoch, clear_epoch, text));
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        let Some(job) = &self.history_rewrite_job else {
            return;
        };
        match job.receiver.try_recv() {
            Ok(result) => {
                let job_at = job.at;
                let job_epoch = job.epoch;
                let clear_epoch = job.clear_epoch;
                let target = feedback::Copied::HistoryRewrite {
                    at: job_at,
                    epoch: job_epoch,
                };
                self.history_rewrite_job = None;
                // Discard stale completions if History was cleared or left meanwhile.
                if job_epoch != self.settings_cache.history_epoch {
                    return;
                }
                match result {
                    Ok(rewritten) => {
                        if self.settings_cache.pending_copy.is_none() {
                            self.copy_in_settings_checked(rewritten, target, Some(clear_epoch));
                        } else {
                            self.pending_history_rewrite =
                                Some((job_at, job_epoch, clear_epoch, rewritten));
                            ctx.request_repaint_after(Duration::from_millis(50));
                        }
                    }
                    Err(error) => {
                        self.shared
                            .set_error(format!("Copy rewritten transcript: {error:#}"));
                    }
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.history_rewrite_job = None;
                self.shared
                    .set_error("Copy rewritten transcript stopped before finishing.");
            }
        }
    }
}

pub(super) fn rewrite_history_by_style(
    entry: &HistoryEntry,
    config: &UserConfig,
    style: AppStyle,
) -> String {
    let source = if !entry.raw.trim().is_empty() {
        entry.raw.as_str()
    } else {
        entry.text.as_str()
    };
    let mut options = style.options(&config.text_cleanup);
    options.vocabulary = config.vocabulary.clone();
    options.sounds_like = config.sounds_like_replacements();
    let cleaned = mumbl_core::clean_text_with_options(source, &config.replacements, &options);
    style.finish(cleaned)
}

fn diff_layout_job(spans: &[DiffSpan], is_raw: bool) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let font = FontId::proportional(12.5);
    for span in spans {
        let (color, background) = match (span.kind, is_raw) {
            (DiffKind::Equal, true) => (theme::MUTED, Color32::TRANSPARENT),
            (DiffKind::Equal, false) => (theme::TEXT, Color32::TRANSPARENT),
            (DiffKind::Changed, true) => (
                Color32::from_rgb(255, 182, 182),
                theme::DANGER.gamma_multiply(0.24),
            ),
            (DiffKind::Changed, false) => (theme::TEXT, theme::ACCENT.gamma_multiply(0.32)),
        };
        job.append(
            &span.text,
            0.0,
            TextFormat {
                font_id: font.clone(),
                color,
                background,
                ..Default::default()
            },
        );
    }
    job
}

fn diff_column(ui: &mut Ui, width: f32, title: &str, job: egui::text::LayoutJob) {
    egui::Frame::new()
        .fill(theme::WINDOW)
        .stroke(egui::Stroke::new(1., theme::CARD_STROKE))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width((width - 20.).max(80.));
            ui.spacing_mut().item_spacing.y = 4.;
            ui.label(muted(title).size(11.5).family(crate::fonts::semibold()));
            ui.add(egui::Label::new(job).wrap().selectable(true));
        });
}

fn show_raw_final_diff(ui: &mut Ui, raw: &str, final_text: &str) {
    let diff = diff_texts(raw, final_text);
    let raw_job = diff_layout_job(&diff.raw, true);
    let final_job = diff_layout_job(&diff.final_text, false);
    let available = ui.available_width();
    ui.add_space(4.);
    if available >= 440. {
        let gap = 8.;
        let half = (available - gap) / 2.;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            diff_column(ui, half, "Raw", raw_job);
            diff_column(ui, half, "Final", final_job);
        });
    } else {
        ui.spacing_mut().item_spacing.y = 6.;
        diff_column(ui, available, "Raw", raw_job);
        diff_column(ui, available, "Final", final_job);
    }
}
