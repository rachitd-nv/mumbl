use super::*;
use crate::history::{self, HistoryEntry};
use egui::{Align, Layout, Ui};

const CONFIRM: Duration = Duration::from_secs(4);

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
                    count > 0 || self.settings_cache.retry_clear,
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
                .filter(|e| query.is_empty() || e.text.to_lowercase().contains(&query));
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

    fn clear_transcripts(&mut self, expected: Option<u64>) {
        self.history_clear_armed = None;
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
            if keep && entry.memory_only {
                meta.push_str("  ·  Session only");
            }
            ui.allocate_ui_with_layout(
                egui::vec2(
                    ui.available_width() - ICON_BUTTON_SIZE - ui.spacing().item_spacing.x,
                    ICON_BUTTON_SIZE,
                ),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(egui::Label::new(muted(meta).size(12.)).wrap());
                },
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let target = feedback::Copied::History {
                    at: entry.at,
                    epoch: self.settings_cache.history_epoch,
                };
                self.copy_button(ui, "Copy transcript", &entry.text, target);
            });
        });
        let display_text = entry.text.trim();
        ui.add(egui::Label::new(display_text).wrap().selectable(true));
        if !entry.raw.is_empty() && entry.raw != display_text {
            egui::CollapsingHeader::new(muted("Raw transcript").size(12.))
                .icon(|ui, openness, response| {
                    let icon = if openness > 0.5 {
                        Icon::Down
                    } else {
                        Icon::Chevron
                    };
                    icons::draw(ui.painter(), response.rect.center(), icon, theme::MUTED);
                })
                .show_unindented(ui, |ui| {
                    ui.add(
                        egui::Label::new(muted(&entry.raw).size(13.))
                            .wrap()
                            .selectable(true),
                    );
                });
        }
        ui.add_space(12.);
    }
}
