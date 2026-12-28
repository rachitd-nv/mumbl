//! The panel tray icon (StatusNotifierItem), for quick actions without Settings.

use crate::session::{Shared, lock};
use eframe::egui;
use ksni::blocking::TrayMethods;
use mumbl_core::ControlCommand;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    thread,
};

const AUTOSTART_FILE: &str = "io.mumbl.Mumbl.desktop";

#[derive(Debug)]
enum Action {
    Command(ControlCommand),
    /// Pause (true) or resume the dictation shortcut.
    PauseShortcuts(bool),
    Quit,
    Failed(String),
}

struct MumblTray {
    /// Installed speech models as (name, label), and the one in use.
    models: Vec<(&'static str, &'static str)>,
    active: String,
    launch_at_login: bool,
    shortcuts_paused: bool,
    /// Quitting now would throw away the take in progress.
    busy: bool,
    config_home: PathBuf,
    /// Where the system-wide autostart entries are, from XDG_CONFIG_DIRS.
    system_autostart: Vec<PathBuf>,
    act: Box<dyn Fn(Action) + Send>,
    reload: Box<dyn Fn(&mut MumblTray) + Send>,
}

/// Shows the tray icon. Without a tray host (plain GNOME) it shows nothing.
pub(crate) fn spawn(shared: Arc<Shared>) {
    let Some(config_home) = mumbl_platform::config_path()
        .parent()
        .and_then(Path::parent)
        .map(Path::to_owned)
    else {
        return;
    };
    let tray = MumblTray {
        models: Vec::new(),
        active: String::new(),
        launch_at_login: false,
        shortcuts_paused: false,
        busy: false,
        config_home,
        system_autostart: system_autostart_dirs(),
        act: Box::new({
            let shared = shared.clone();
            move |action| act(&shared, action)
        }),
        reload: Box::new(move |tray| {
            tray.active = lock(&shared.config).model.clone();
            tray.models =
                installed_models(&tray.active, |name| mumbl_asr::model_path(name).is_file());
            tray.launch_at_login = launch_at_login(&tray.config_home, &tray.system_autostart);
            tray.shortcuts_paused = shared.shortcuts_paused.load(Ordering::SeqCst);
            tray.busy = take_unfinished(&shared);
        }),
    };
    // Connecting to D-Bus can be slow; never hold up the window for it.
    thread::spawn(move || {
        let mut tray = tray;
        tray.reload();
        // At login the panel may register its watcher after Mumbl starts.
        match tray.assume_sni_available(true).spawn() {
            // The service runs until the process exits.
            Ok(handle) => std::mem::forget(handle),
            Err(error) => eprintln!("No tray icon: {error}"),
        }
    });
}

fn act(shared: &Arc<Shared>, action: Action) {
    match action {
        Action::Command(command) => {
            let shared = shared.clone();
            // Paste waits for the focused window; keep the tray responsive.
            thread::spawn(move || {
                let response = crate::control::execute(shared.clone(), command);
                // Settings shows the error; the tray has nowhere to.
                if !response.ok {
                    report(&shared, response.message);
                }
            });
        }
        Action::PauseShortcuts(paused) => {
            shared.shortcuts_paused.store(paused, Ordering::SeqCst);
        }
        Action::Failed(message) => {
            report(shared, message);
        }
        // The menu disables Quit mid-dictation, but it may be stale.
        Action::Quit if take_unfinished(shared) => {}
        Action::Quit => {
            if let Some(ctx) = lock(&shared.context).as_ref() {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
                ctx.request_repaint();
            }
        }
    }
}

/// Opens Settings, where the error shows. An earlier dictation error stays:
/// it explains more than a refused menu action does.
fn report(shared: &Arc<Shared>, message: String) {
    if lock(&shared.error).is_none() {
        shared.set_error(message);
    }
    crate::control::execute(shared.clone(), ControlCommand::Show);
}

/// Recording, transcribing, or still delivering (`Ready`, which Quit's cancel
/// would also discard).
fn take_unfinished(shared: &Shared) -> bool {
    let phase = lock(&shared.machine).phase();
    crate::session::phase_busy(phase) || phase == mumbl_core::SessionPhase::Ready
}

fn installed_models(
    active: &str,
    installed: impl Fn(&str) -> bool,
) -> Vec<(&'static str, &'static str)> {
    let active = mumbl_asr::canonical_model_name(active);
    mumbl_asr::MODEL_PROFILES
        .iter()
        .map(|p| (p.name, p.label))
        .chain(mumbl_asr::UNLISTED_MODELS.iter().map(|&n| (n, n)))
        .filter(|(name, _)| *name == active || installed(name))
        .collect()
}

impl MumblTray {
    /// Rereads the models and the autostart entry, which may have changed elsewhere.
    fn reload(&mut self) {
        let reload = std::mem::replace(&mut self.reload, Box::new(|_| {}));
        reload(self);
        self.reload = reload;
    }
}

impl ksni::Tray for MumblTray {
    fn id(&self) -> String {
        "io.mumbl.Mumbl".into()
    }

    /// Shown on hover by most panels, so a forgotten pause is visible.
    fn title(&self) -> String {
        if self.shortcuts_paused {
            "Mumbl (shortcuts paused)".into()
        } else {
            "Mumbl".into()
        }
    }

    fn icon_name(&self) -> String {
        "io.mumbl.Mumbl".into()
    }

    /// For runs from a build tree, where the themed icon isn't installed.
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let icon = crate::icon::app_icon();
        let data = icon
            .rgba
            .chunks_exact(4)
            .flat_map(|p| [p[3], p[0], p[1], p[2]])
            .collect();
        vec![ksni::Icon {
            width: icon.width as i32,
            height: icon.height as i32,
            data,
        }]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        (self.act)(Action::Command(ControlCommand::Show));
    }

    fn menu_about_to_show(&mut self) {
        self.reload();
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        let active = mumbl_asr::canonical_model_name(&self.active);
        let models = RadioGroup {
            selected: self
                .models
                .iter()
                .position(|(name, _)| *name == active)
                .unwrap_or(usize::MAX),
            select: Box::new(|tray: &mut Self, index| {
                // The radio follows the saved model on the next reload, not the click.
                if let Some(&(name, _)) = tray.models.get(index) {
                    let name = name.to_owned();
                    (tray.act)(Action::Command(ControlCommand::ModelUse { name }));
                }
            }),
            options: self
                .models
                .iter()
                .map(|&(_, label)| RadioItem {
                    label: label.to_owned(),
                    ..Default::default()
                })
                .collect(),
        };
        let item = |label: &str, action: fn() -> Action| -> MenuItem<Self> {
            StandardItem {
                label: label.into(),
                enabled: !(self.busy && matches!(action(), Action::Quit)),
                activate: Box::new(move |tray: &mut Self| (tray.act)(action())),
                ..Default::default()
            }
            .into()
        };
        vec![
            item("Open Settings", || Action::Command(ControlCommand::Show)),
            item("Paste last dictation", || {
                Action::Command(ControlCommand::PasteLast)
            }),
            StandardItem {
                label: if self.shortcuts_paused {
                    "Resume shortcuts"
                } else {
                    "Pause shortcuts"
                }
                .into(),
                activate: Box::new(|tray: &mut Self| {
                    // Flipped here too, so the label is right before the next reload.
                    tray.shortcuts_paused = !tray.shortcuts_paused;
                    (tray.act)(Action::PauseShortcuts(tray.shortcuts_paused));
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            SubMenu {
                label: "Speech model".into(),
                submenu: vec![models.into()],
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Launch at login".into(),
                checked: self.launch_at_login,
                activate: Box::new(|tray: &mut Self| {
                    let enable = !tray.launch_at_login;
                    match set_launch_at_login(
                        &tray.config_home,
                        &tray.system_autostart,
                        enable,
                        &exe_path(),
                    ) {
                        Ok(()) => tray.launch_at_login = enable,
                        Err(error) => (tray.act)(Action::Failed(format!(
                            "Could not change Launch at login: {error}"
                        ))),
                    }
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            item("Quit Mumbl", || Action::Quit),
        ]
    }
}

/// Whether the session starts Mumbl: the user's own autostart entry decides,
/// else the one the .deb installs system-wide.
fn launch_at_login(config_home: &Path, system: &[PathBuf]) -> bool {
    match std::fs::read_to_string(config_home.join("autostart").join(AUTOSTART_FILE)) {
        Ok(entry) => !entry
            .lines()
            .any(|l| matches!(l.trim(), "Hidden=true" | "X-GNOME-Autostart-enabled=false")),
        Err(_) => system.iter().any(|dir| dir.join(AUTOSTART_FILE).is_file()),
    }
}

fn system_autostart_dirs() -> Vec<PathBuf> {
    std::env::var("XDG_CONFIG_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/etc/xdg".into())
        .split(':')
        .map(|dir| Path::new(dir).join("autostart"))
        .collect()
}

/// Changes only Mumbl's own entry in the user's autostart folder. Off writes
/// `Hidden=true`, which also overrides the .deb's system-wide entry; on
/// removes that override when the system entry exists.
fn set_launch_at_login(
    config_home: &Path,
    system: &[PathBuf],
    enabled: bool,
    exe: &Path,
) -> std::io::Result<()> {
    let dir = config_home.join("autostart");
    let path = dir.join(AUTOSTART_FILE);
    if enabled && system.iter().any(|d| d.join(AUTOSTART_FILE).is_file()) {
        return match std::fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(&dir)?;
    let entry = include_str!("../../../packaging/io.mumbl.Mumbl-autostart.desktop.in")
        .replace("@EXEC@", &exec_arg(exe));
    let entry = if enabled {
        entry
    } else {
        format!("{entry}Hidden=true\n")
    };
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    std::io::Write::write_all(&mut file, entry.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

/// This executable, without the " (deleted)" Linux adds after an upgrade
/// replaces it while running.
fn exe_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| "mumbl".into());
    match exe.to_str().and_then(|e| e.strip_suffix(" (deleted)")) {
        Some(path) => path.into(),
        None => exe,
    }
}

/// `path` as one argument of a desktop entry's Exec key: quoted when it has
/// a reserved character, with `%` doubled and backslashes escaped twice.
fn exec_arg(path: &Path) -> String {
    let path = path.to_string_lossy().replace('%', "%%");
    if !path.chars().any(|c| " \t\n\"'\\><~|&;$*?#()`".contains(c)) {
        return path;
    }
    let mut quoted = String::from("\"");
    for c in path.chars() {
        match c {
            '"' | '`' | '$' => quoted.push_str(&format!("\\\\{c}")),
            '\\' => quoted.push_str("\\\\\\\\"),
            c => quoted.push(c),
        }
    }
    quoted + "\""
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;
    use std::sync::Mutex;

    fn tray(config_home: &Path) -> (MumblTray, Arc<Mutex<Vec<Action>>>) {
        let system = config_home.join("system-autostart");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let tray = MumblTray {
            models: installed_models("tiny.en", |name| name == mumbl_asr::PARAKEET_MODEL),
            active: "tiny.en".into(),
            launch_at_login: false,
            shortcuts_paused: false,
            busy: false,
            config_home: config_home.to_owned(),
            system_autostart: vec![system],
            act: Box::new({
                let seen = seen.clone();
                move |action| seen.lock().unwrap().push(action)
            }),
            reload: Box::new(|_| {}),
        };
        (tray, seen)
    }

    fn click(tray: &mut MumblTray, label: &str) {
        for item in tray.menu() {
            match item {
                ksni::MenuItem::Standard(i) if i.label == label => return (i.activate)(tray),
                ksni::MenuItem::Checkmark(i) if i.label == label => return (i.activate)(tray),
                ksni::MenuItem::SubMenu(s) if s.label == label => {
                    let ksni::MenuItem::RadioGroup(group) = &s.submenu[0] else {
                        panic!("no model list")
                    };
                    return (group.select)(tray, group.options.len() - 1);
                }
                _ => {}
            }
        }
        panic!("no {label} item");
    }

    #[test]
    fn menu_items_run_the_matching_control_commands() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tray, seen) = tray(dir.path());
        // Installed models, plus the one in use even when it's missing.
        let names: Vec<_> = tray.models.iter().map(|m| m.0).collect();
        assert_eq!(names, [mumbl_asr::PARAKEET_MODEL, "tiny.en"]);
        click(&mut tray, "Open Settings");
        click(&mut tray, "Paste last dictation");
        click(&mut tray, "Pause shortcuts");
        assert_eq!(tray.title(), "Mumbl (shortcuts paused)");
        click(&mut tray, "Resume shortcuts");
        assert_eq!(tray.title(), "Mumbl");
        click(&mut tray, "Quit Mumbl");
        tray.activate(0, 0);
        assert_eq!(
            format!("{:?}", seen.lock().unwrap()),
            "[Command(Show), Command(PasteLast), PauseShortcuts(true), PauseShortcuts(false), Quit, Command(Show)]"
        );
        let (mut tray, seen) = self::tray(dir.path());
        tray.busy = true;
        let quit = tray.menu().into_iter().find_map(|item| match item {
            ksni::MenuItem::Standard(i) if i.label == "Quit Mumbl" => Some(i.enabled),
            _ => None,
        });
        assert_eq!(
            quit,
            Some(false),
            "Quit mid-dictation would discard the take"
        );
        tray.models.swap(0, 1);
        click(&mut tray, "Speech model");
        assert_eq!(
            format!("{:?}", seen.lock().unwrap()),
            format!(
                "[Command(ModelUse {{ name: {:?} }})]",
                mumbl_asr::PARAKEET_MODEL
            )
        );
    }

    #[test]
    fn pause_shortcuts_sets_the_flag_the_listeners_read() {
        let shared = Arc::new(Shared::new());
        act(&shared, Action::PauseShortcuts(true));
        assert!(shared.shortcuts_paused.load(Ordering::SeqCst));
        act(&shared, Action::PauseShortcuts(false));
        assert!(!shared.shortcuts_paused.load(Ordering::SeqCst));
    }

    #[test]
    fn launch_at_login_writes_only_mumbls_own_autostart_entry() {
        let home = tempfile::tempdir().unwrap();
        let autostart = home.path().join("autostart");
        std::fs::create_dir_all(&autostart).unwrap();
        std::fs::write(autostart.join("other.desktop"), "keep").unwrap();
        let system = [home.path().join("system-autostart")];
        let enabled = || launch_at_login(home.path(), &system);
        assert!(!enabled());
        let (mut tray, _) = tray(home.path());
        click(&mut tray, "Launch at login");
        assert!(tray.launch_at_login && enabled());
        let entry = std::fs::read_to_string(autostart.join(AUTOSTART_FILE)).unwrap();
        assert!(entry.contains("Exec=") && !entry.contains("@EXEC@"));
        click(&mut tray, "Launch at login");
        assert!(!tray.launch_at_login && !enabled());
        // Off overrides the system-wide entry the .deb installs.
        std::fs::create_dir_all(&system[0]).unwrap();
        std::fs::write(system[0].join(AUTOSTART_FILE), "").unwrap();
        assert!(!enabled());
        // On again just drops the override, leaving the .deb's entry to start it.
        click(&mut tray, "Launch at login");
        assert!(enabled() && !autostart.join(AUTOSTART_FILE).exists());
        std::fs::write(
            autostart.join(AUTOSTART_FILE),
            "[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n",
        )
        .unwrap();
        assert!(!enabled());
        assert_eq!(
            std::fs::read_to_string(autostart.join("other.desktop")).unwrap(),
            "keep"
        );
        assert_eq!(exec_arg(Path::new("/usr/bin/mumbl")), "/usr/bin/mumbl");
        assert_eq!(
            exec_arg(Path::new("/home/a b/mumbl")),
            "\"/home/a b/mumbl\""
        );
        assert_eq!(exec_arg(Path::new("/opt/100%/mumbl")), "/opt/100%%/mumbl");
        assert_eq!(exec_arg(Path::new("/x/a&(b)/mumbl")), "\"/x/a&(b)/mumbl\"");
        assert_eq!(exec_arg(Path::new(r#"/x/"$`\"#)), r#""/x/\\"\\$\\`\\\\""#);
    }

    #[test]
    fn without_a_session_bus_the_tray_reports_an_error_instead_of_failing() {
        if std::env::var_os("MUMBL_TRAY_TEST").is_some() {
            let (tray, _) = tray(Path::new("/nonexistent"));
            assert!(tray.assume_sni_available(true).spawn().is_err());
            return;
        }
        // In a child process, so no other test sees the changed environment.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tray::tests::without_a_session_bus_the_tray_reports_an_error_instead_of_failing",
            ])
            .env("MUMBL_TRAY_TEST", "1")
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
    }
}
