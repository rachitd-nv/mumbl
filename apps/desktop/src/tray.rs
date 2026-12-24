//! The panel tray icon (StatusNotifierItem), for quick actions without Settings.

use crate::session::{Shared, lock};
use eframe::egui;
use ksni::blocking::TrayMethods;
use mumbl_core::ControlCommand;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};

const AUTOSTART_FILE: &str = "io.mumbl.Mumbl.desktop";

#[derive(Debug)]
enum Action {
    Command(ControlCommand),
    Quit,
}

struct MumblTray {
    /// Installed speech models as (name, label), and the one in use.
    models: Vec<(&'static str, &'static str)>,
    active: String,
    launch_at_login: bool,
    config_home: PathBuf,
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
        config_home,
        act: Box::new({
            let shared = shared.clone();
            move |action| act(&shared, action)
        }),
        reload: Box::new(move |tray| {
            tray.active = lock(&shared.config).model.clone();
            tray.models =
                installed_models(&tray.active, |name| mumbl_asr::model_path(name).is_file());
            tray.launch_at_login = launch_at_login(&tray.config_home, &system_autostart_dirs());
        }),
    };
    // Connecting to D-Bus can be slow; never hold up the window for it.
    thread::spawn(move || {
        let mut tray = tray;
        tray.reload();
        match tray.spawn() {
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
                if !response.ok {
                    *lock(&shared.error) = Some(response.message);
                    shared.repaint();
                }
            });
        }
        Action::Quit => {
            if let Some(ctx) = lock(&shared.context).as_ref() {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
                ctx.request_repaint();
            }
        }
    }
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

    fn title(&self) -> String {
        "Mumbl".into()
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
                if let Some(&(name, _)) = tray.models.get(index) {
                    tray.active = name.to_owned();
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
                    let exe = std::env::current_exe().unwrap_or_else(|_| "mumbl".into());
                    match set_launch_at_login(&tray.config_home, enable, &exe) {
                        Ok(()) => tray.launch_at_login = enable,
                        Err(error) => eprintln!("Could not change Launch at login: {error}"),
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
        Ok(entry) => !entry.lines().any(|l| l.trim() == "Hidden=true"),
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

/// Writes Mumbl's own entry in the user's autostart folder. Turning it off
/// writes `Hidden=true`, which also overrides the .deb's system-wide entry.
fn set_launch_at_login(config_home: &Path, enabled: bool, exe: &Path) -> std::io::Result<()> {
    let dir = config_home.join("autostart");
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
    file.persist(dir.join(AUTOSTART_FILE))?;
    Ok(())
}

/// The desktop-entry Exec quoting for a path with spaces or quotes.
fn exec_arg(path: &Path) -> String {
    let path = path.to_string_lossy();
    if path
        .chars()
        .any(|c| c.is_whitespace() || "\"'\\`$".contains(c))
    {
        let escaped: String = path
            .chars()
            .flat_map(|c| match c {
                '"' | '`' | '$' | '\\' => vec!['\\', c],
                c => vec![c],
            })
            .collect();
        format!("\"{}\"", escaped.replace('\\', "\\\\"))
    } else {
        path.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;
    use std::sync::Mutex;

    fn tray(config_home: &Path) -> (MumblTray, Arc<Mutex<Vec<Action>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let tray = MumblTray {
            models: installed_models("tiny.en", |name| name == mumbl_asr::PARAKEET_MODEL),
            active: "tiny.en".into(),
            launch_at_login: false,
            config_home: config_home.to_owned(),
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
        click(&mut tray, "Quit Mumbl");
        tray.activate(0, 0);
        assert_eq!(
            format!("{:?}", seen.lock().unwrap()),
            "[Command(Show), Command(PasteLast), Quit, Command(Show)]"
        );
        let (mut tray, seen) = self::tray(dir.path());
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
    fn launch_at_login_writes_only_mumbls_own_autostart_entry() {
        let home = tempfile::tempdir().unwrap();
        let system = tempfile::tempdir().unwrap();
        let autostart = home.path().join("autostart");
        std::fs::create_dir_all(&autostart).unwrap();
        std::fs::write(autostart.join("other.desktop"), "keep").unwrap();
        let system = [system.path().join("autostart")];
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
        std::fs::remove_file(autostart.join(AUTOSTART_FILE)).unwrap();
        assert!(enabled());
        assert_eq!(
            std::fs::read_to_string(autostart.join("other.desktop")).unwrap(),
            "keep"
        );
        assert_eq!(exec_arg(Path::new("/usr/bin/mumbl")), "/usr/bin/mumbl");
        assert_eq!(
            exec_arg(Path::new("/home/a b/mumbl")),
            "\"/home/a b/mumbl\""
        );
    }

    #[test]
    fn without_a_session_bus_the_tray_reports_an_error_instead_of_failing() {
        if std::env::var_os("MUMBL_TRAY_TEST").is_some() {
            let (tray, _) = tray(Path::new("/nonexistent"));
            assert!(tray.spawn().is_err());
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
