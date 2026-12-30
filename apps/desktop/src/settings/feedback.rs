//! Independent snapshots keep device discovery and model checks off the draw path.
use super::*;
use std::{
    collections::BTreeMap,
    sync::mpsc::{self, Receiver, TryRecvError},
};

const TTL: Duration = Duration::from_secs(4);
const COPY_FEEDBACK: Duration = Duration::from_millis(1500);

#[derive(Default)]
pub(super) struct Desktop {
    pub report: Option<mumbl_platform::CapabilityReport>,
    pub default_source: Option<String>,
    pub snippets: std::path::PathBuf,
}

impl Desktop {
    fn read() -> Self {
        let mut report = mumbl_platform::doctor();
        report.audio_sources.retain(|source| !source.monitor);
        Self {
            report: Some(report),
            default_source: mumbl_platform::default_audio_source_name(),
            snippets: mumbl_platform::snippets_dir(),
        }
    }

    pub fn sources(&self) -> &[mumbl_platform::AudioSource] {
        self.report
            .as_ref()
            .map_or(&[], |report| &report.audio_sources)
    }

    pub fn device(&self, name: Option<&str>) -> Option<&str> {
        let name = name.or(self.default_source.as_deref())?;
        self.sources()
            .iter()
            .find(|source| source.name == name)
            .map(|s| s.description.as_str())
    }
}

#[derive(Default)]
pub(super) struct Models {
    // No entry means the path has not been checked yet.
    pub sizes: BTreeMap<String, Option<u64>>,
    pub vad: Option<bool>,
    pub directory: std::path::PathBuf,
}

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub(super) enum Availability {
    Checking,
    Missing,
    Installed,
    Selected,
}

impl Models {
    fn read(selected: String) -> Self {
        let mut sizes = BTreeMap::new();
        for name in mumbl_asr::MODEL_PROFILES
            .iter()
            .map(|p| p.name)
            .chain([selected.as_str()])
        {
            sizes.entry(name.to_owned()).or_insert_with(|| {
                mumbl_asr::model_path(name)
                    .metadata()
                    .ok()
                    .filter(|m| m.is_file())
                    .map(|m| m.len())
            });
        }
        Self {
            sizes,
            directory: mumbl_platform::model_dir(),
            vad: Some(mumbl_asr::installed_vad_model().is_some()),
        }
    }

    pub fn availability(&self, name: &str, selected: &str) -> Availability {
        match self.sizes.get(name) {
            None => Availability::Checking,
            Some(None) => Availability::Missing,
            Some(Some(_)) if name == selected => Availability::Selected,
            Some(Some(_)) => Availability::Installed,
        }
    }
}

#[derive(Default)]
struct Probe<T> {
    snapshot: T,
    refreshed: Option<Instant>,
    pending: Option<Receiver<(T, Instant)>>,
    discard: bool,
}

impl<T: Send + 'static> Probe<T> {
    fn invalidate(&mut self) {
        self.refreshed = None;
        self.discard = self.pending.is_some();
    }

    fn needs_refresh(&self) -> bool {
        self.refreshed.is_none() || self.pending.is_some()
    }

    fn update(&mut self, ctx: &egui::Context, read: impl FnOnce() -> T + Send + 'static) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok((data, at)) if !self.discard && at.elapsed() < TTL => {
                    self.snapshot = data;
                    self.refreshed = Some(at);
                }
                Err(TryRecvError::Disconnected) => self.refreshed = Some(Instant::now()),
                _ => {}
            }
            self.pending = None;
            self.discard = false;
        }
        if let Some(remaining) = self.refreshed.and_then(|at| TTL.checked_sub(at.elapsed())) {
            ctx.request_repaint_after(remaining);
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send((read(), Instant::now()));
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Copied {
    History { at: i64, epoch: u64 },
    HistoryRewrite { at: i64, epoch: u64 },
    Diagnostics,
    Command,
    Path,
}

#[derive(Default)]
pub(crate) struct SettingsCache {
    desktop: Probe<Desktop>,
    models: Probe<Models>,
    ollama: Probe<crate::transforms::OllamaDiscovery>,
    #[cfg(test)]
    frozen: bool,
    pub(super) focus: Option<Destination>,
    pub(super) more_models: bool,
    /// The shortcut just changed, to confirm it in its row.
    pub(super) hotkey_saved: Option<(crate::input::HotkeySlot, Instant)>,
    pub(super) history_epoch: u64,
    pub(super) retry_clear: bool,
    pub(super) pending_copy: Option<Receiver<Copied>>,
    /// A CSV import or export waiting on the file chooser; `None` when cancelled.
    pub(super) vocabulary_file: Option<Receiver<Option<String>>>,
    pub(super) vocabulary_file_done: Option<String>,
    pub(super) last_copy: Option<(Copied, Instant)>,
    pub(super) target: Option<&'static str>,
    pub(crate) onboarding: Option<super::onboarding::Onboarding>,
    pub(super) dropped: std::sync::Arc<std::sync::Mutex<super::dropped::Dropped>>,
}

impl SettingsCache {
    pub(super) fn recently_copied(&self, target: Copied) -> bool {
        self.last_copy.is_some_and(|(last, _)| last == target)
    }

    pub(crate) fn new(shared: &crate::session::Shared) -> Self {
        Self {
            retry_clear: shared.has_unretained_history(),
            ..Self::default()
        }
    }
    pub(super) fn desktop(&self) -> &Desktop {
        &self.desktop.snapshot
    }
    pub(super) fn models(&self) -> &Models {
        &self.models.snapshot
    }
    pub(crate) fn ollama(&self) -> &crate::transforms::OllamaDiscovery {
        &self.ollama.snapshot
    }
    pub(crate) fn refresh_ollama(&mut self) {
        self.ollama.invalidate();
    }
    pub(super) fn refresh_models(&mut self) {
        self.models.invalidate();
    }
    pub(crate) fn refresh(&mut self) {
        self.desktop.invalidate();
        self.refresh_models();
        self.ollama.invalidate();
    }

    pub(super) fn update(
        &mut self,
        ctx: &egui::Context,
        shared: &crate::session::Shared,
        page: SettingsPage,
    ) {
        #[cfg(test)]
        if self.frozen {
            return;
        }
        if !shared.model_installing.load(Ordering::SeqCst)
            && let Some(name) = self.target.take()
        {
            // Switching between English-only and multilingual models can
            // move the selected model from More models to the comparison.
            let config = lock(&shared.config);
            if self.more_models && config.model == name && model::selection_is_featured(&config) {
                self.more_models = false;
            }
            drop(config);
            self.models.snapshot.sizes.remove(name);
            self.refresh_models();
        }
        let model = lock(&shared.config).model.clone();
        self.models.update(ctx, move || Models::read(model));
        // Keep the rows under the pointer and keyboard stable during device changes.
        if !egui::Popup::is_any_open(ctx)
            && matches!(
                page,
                SettingsPage::Dictation
                    | SettingsPage::Audio
                    | SettingsPage::Diagnostics
                    | SettingsPage::Setup
            )
        {
            self.desktop.update(ctx, Desktop::read);
        }
        if page == SettingsPage::Transforms
            && (!egui::Popup::is_any_open(ctx) || self.ollama.needs_refresh())
        {
            self.ollama
                .update(ctx, crate::transforms::discover_local_models);
        }
    }

    #[cfg(test)]
    pub(super) fn fixture_report(&mut self) -> &mut mumbl_platform::CapabilityReport {
        self.desktop.snapshot.report.as_mut().unwrap()
    }

    #[cfg(test)]
    pub(super) fn fixture_desktop(&mut self) -> &mut Desktop {
        &mut self.desktop.snapshot
    }

    #[cfg(test)]
    pub(super) fn fixture_models(&mut self) -> &mut Models {
        &mut self.models.snapshot
    }

    #[cfg(test)]
    pub(super) fn seed_ollama(&mut self, discovery: crate::transforms::OllamaDiscovery) {
        self.ollama.snapshot = discovery;
        self.ollama.refreshed = Some(Instant::now());
    }

    #[cfg(test)]
    pub(super) fn seed(&mut self, desktop: Desktop, models: Models) {
        self.frozen = true;
        self.desktop.snapshot = desktop;
        self.models.snapshot = models;
        self.ollama.snapshot =
            crate::transforms::OllamaDiscovery::Unavailable("Ollama is not running".into());
        self.desktop.refreshed = Some(Instant::now());
        self.models.refreshed = Some(Instant::now());
        self.ollama.refreshed = Some(Instant::now());
    }
}

impl MumblApp {
    pub(super) fn copy_button(
        &mut self,
        ui: &mut egui::Ui,
        label: &str,
        text: &str,
        target: Copied,
    ) {
        let icon = if self.settings_cache.recently_copied(target) {
            Icon::Copied
        } else {
            Icon::Copy
        };
        if icon_button(ui, icon, label).clicked() {
            self.copy_in_settings(text.to_owned(), target);
        }
    }

    pub(super) fn copy_in_settings(&mut self, text: String, target: Copied) {
        self.copy_in_settings_checked(text, target, None);
    }

    pub(super) fn copy_in_settings_checked(
        &mut self,
        text: String,
        target: Copied,
        history_clear_epoch: Option<u64>,
    ) {
        if self.settings_cache.pending_copy.is_some() {
            return;
        }
        let shared = self.shared.clone();
        let (tx, rx) = mpsc::channel();
        self.settings_cache.last_copy = None;
        self.settings_cache.pending_copy = Some(rx);
        thread::spawn(move || {
            // Re-check clear epoch right before touching the clipboard so a
            // queued History copy cannot republish entries cleared meanwhile.
            let cleared = history_clear_epoch
                .is_some_and(|epoch| shared.history_clear_epoch.load(Ordering::SeqCst) != epoch);
            if !cleared {
                match shared.copy_manually(&text) {
                    Ok(()) => {
                        let _ = tx.send(target);
                    }
                    Err(error) => shared.set_error(format!("Could not copy. {error:#}")),
                }
            }
            drop(tx);
            shared.repaint();
        });
    }

    pub(super) fn poll_copy(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.settings_cache.pending_copy {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(Copied::Path) => self.shared.notify("File path copied."),
                Ok(target @ Copied::HistoryRewrite { .. }) => {
                    self.settings_cache.last_copy = Some((target, Instant::now()));
                    self.shared.notify("Rewritten transcript copied.");
                }
                Ok(target) => self.settings_cache.last_copy = Some((target, Instant::now())),
                Err(TryRecvError::Disconnected) => {}
            }
            self.settings_cache.pending_copy = None;
        }
        // Pointer movement can consume a delayed repaint before the checkmark expires.
        if let Some((_, since)) = self.settings_cache.last_copy {
            if let Some(remaining) = COPY_FEEDBACK.checked_sub(since.elapsed()) {
                ctx.request_repaint_after(remaining);
            } else {
                self.settings_cache.last_copy = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_name_is_not_installation_evidence() {
        let mut models = Models::default();
        assert_eq!(models.availability("a", "a"), Availability::Checking);
        models.sizes.insert("a".into(), None);
        assert_eq!(models.availability("a", "a"), Availability::Missing);
        models.sizes.insert("a".into(), Some(123));
        assert_eq!(models.availability("a", "b"), Availability::Installed);
        assert_eq!(models.availability("a", "a"), Availability::Selected);
    }

    #[test]
    fn stale_probe_cannot_replace_a_new_choice() {
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        let mut probe = Probe {
            pending: Some(rx),
            snapshot: 4,
            ..Default::default()
        };
        probe.invalidate();
        probe.update(&ctx, || panic!("second concurrent probe"));
        tx.send((5, Instant::now())).unwrap();
        probe.update(&ctx, || 6);
        assert_eq!(probe.snapshot, 4);
        let value = probe
            .pending
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        assert_eq!(value.0, 6);
    }
}
