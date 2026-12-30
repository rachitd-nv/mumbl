use anyhow::{Context, Result, bail};
use mumbl_core::{
    ControlCommand, ControlResponse,
    hotkey::{GNOME_PASTE_LAST, GNOME_TOGGLE, GNOME_TRANSFORM, GNOME_TRANSFORM_FIELD},
};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

mod transcribe;

fn main() -> Result<()> {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // Commands take UTF-8 text; only `transcribe` reads a file name as is.
    let args: Vec<String> = raw_args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    match args.get(1).map(String::as_str) {
        Some("doctor") => {
            let report = mumbl_platform::doctor();
            if args.iter().any(|a| a == "--json") {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_doctor(&report);
            }
        }
        Some("install-model") => {
            let name = args
                .get(2)
                .map(String::as_str)
                .unwrap_or(mumbl_asr::DEFAULT_MODEL);
            let path = mumbl_asr::install_model(name)?;
            println!("Installed {name} at {}", path.display());
        }
        Some("bind-gnome") => bind_gnome()?,
        Some("test-insert") => {
            let text = args.get(2).context("usage: mumblctl test-insert TEXT")?;
            eprintln!("Focus the intended text field. Inserting in 3 seconds…");
            std::thread::sleep(std::time::Duration::from_secs(3));
            println!("Delivery result: {:?}", mumbl_platform::deliver_text(text)?);
        }
        Some("toggle") if raw(&args) => send(ControlCommand::ToggleRaw)?,
        Some("toggle") => send(ControlCommand::Toggle)?,
        Some("start") if raw(&args) => send(ControlCommand::StartRaw)?,
        Some("start") => send(ControlCommand::Start)?,
        Some("stop") => send(ControlCommand::Stop)?,
        Some("cancel") => send(ControlCommand::Cancel)?,
        Some("show") => send(ControlCommand::Show)?,
        Some("setup") => send(ControlCommand::Setup)?,
        Some("status") => send(ControlCommand::Status)?,
        Some("copy-last") => send(ControlCommand::CopyLast)?,
        Some("paste-last") => send(ControlCommand::PasteLast)?,
        Some("transform") => send(ControlCommand::TransformSelection)?,
        Some("transform-field") => send(ControlCommand::TransformField)?,
        Some("vocabulary") => send(vocabulary_command(&args[2..])?)?,
        Some("transcribe") => {
            let code = transcribe::run(&transcribe::parse(&raw_args[2..])?)?;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Some("model") => send(model_command(&args[2..])?)?,
        Some("settings") => send(settings_command(&args[2..])?)?,
        _ => {
            println!(
                "mumblctl <doctor [--json]|install-model [NAME|parakeet|silero-vad]|bind-gnome|test-insert TEXT|toggle [--raw]|start [--raw]|stop|cancel|show|setup|status|copy-last|paste-last|transform|transform-field|vocabulary list|vocabulary add TERM [--sounds-like A,B]|vocabulary remove TERM|vocabulary export|vocabulary import FILE.csv|model list [--json]|model use NAME|model remove NAME|settings list [--json]|settings get KEY|settings set KEY VALUE|transcribe FILE [--model NAME] [--language CODE] [--json]>"
            );
        }
    }
    Ok(())
}

/// `--raw` dictates one take without cleanup, replacements or Transforms.
fn raw(args: &[String]) -> bool {
    args.iter().skip(2).any(|a| a == "--raw")
}

fn vocabulary_command(args: &[String]) -> Result<ControlCommand> {
    const USAGE: &str = "usage: mumblctl vocabulary list | add TERM [--sounds-like A,B] | remove TERM | export | import FILE.csv";
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(match args.as_slice() {
        ["list"] => ControlCommand::VocabularyList,
        ["add", term] => ControlCommand::VocabularyAdd {
            term: (*term).to_owned(),
            sounds_like: Vec::new(),
        },
        ["add", term, "--sounds-like", aliases] => ControlCommand::VocabularyAdd {
            term: (*term).to_owned(),
            sounds_like: aliases.split(',').map(|a| a.trim().to_owned()).collect(),
        },
        ["remove", term] => ControlCommand::VocabularyRemove {
            term: (*term).to_owned(),
        },
        ["export"] => ControlCommand::VocabularyExport,
        ["import", file] => ControlCommand::VocabularyImport {
            csv: std::fs::read_to_string(file).with_context(|| format!("Could not read {file}"))?,
        },
        _ => bail!(USAGE),
    })
}

fn model_command(args: &[String]) -> Result<ControlCommand> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(match args.as_slice() {
        ["list"] => ControlCommand::ModelList { json: false },
        ["list", "--json"] => ControlCommand::ModelList { json: true },
        ["use", name] => ControlCommand::ModelUse {
            name: (*name).to_owned(),
        },
        ["remove", name] => ControlCommand::ModelRemove {
            name: (*name).to_owned(),
        },
        _ => bail!("usage: mumblctl model list [--json] | use NAME | remove NAME"),
    })
}

fn settings_command(args: &[String]) -> Result<ControlCommand> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(match args.as_slice() {
        ["list"] => ControlCommand::SettingsList { json: false },
        ["list", "--json"] => ControlCommand::SettingsList { json: true },
        ["get", key] => ControlCommand::SettingsGet {
            key: (*key).to_owned(),
        },
        ["set", key, value] => ControlCommand::SettingsSet {
            key: (*key).to_owned(),
            value: (*value).to_owned(),
        },
        _ => bail!("usage: mumblctl settings list [--json] | get KEY | set KEY VALUE"),
    })
}

fn send(command: ControlCommand) -> Result<()> {
    let socket = mumbl_platform::socket_path()?;
    if matches!(command, ControlCommand::Show | ControlCommand::Setup) {
        // A desktop relaunch briefly leaves either a stale socket or a server
        // that accepts a connection just before exiting. Wait for an existing
        // replacement first, then launch once and require a complete response.
        for _ in 0..10 {
            if let Ok(response) = stable_show_exchange(&socket, &command) {
                return print_response(response);
            }
            thread::sleep(Duration::from_millis(75));
        }
        launch_mumbl()?;
        for _ in 0..80 {
            if let Ok(response) = stable_show_exchange(&socket, &command) {
                return print_response(response);
            }
            thread::sleep(Duration::from_millis(50));
        }
        bail!("Mumbl was launched but did not become ready to accept commands")
    }

    print_response(exchange(&socket, &command)?)
}

fn stable_show_exchange(socket: &Path, command: &ControlCommand) -> Result<ControlResponse> {
    let response = exchange(socket, command)?;
    thread::sleep(Duration::from_millis(150));
    exchange(socket, &ControlCommand::Status)?;
    Ok(response)
}

/// Longest wait for any command except transforms, which the app itself
/// bounds by the Ollama timeout, and `model use`.
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

fn exchange(socket: &Path, command: &ControlCommand) -> Result<ControlResponse> {
    let mut stream = UnixStream::connect(socket).with_context(|| {
        format!(
            "Mumbl is not running. Start it from the application menu, run `mumbl`, or run `mumblctl show` (socket: {})",
            socket.display()
        )
    })?;
    if !matches!(
        command,
        // `model use` hashes the whole model file first.
        ControlCommand::TransformSelection
            | ControlCommand::TransformField
            | ControlCommand::ModelUse { .. }
    ) && !matches!(command, ControlCommand::SettingsSet { key, .. } if key == "compute_device")
    {
        stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
    }
    serde_json::to_writer(&mut stream, &command)?;
    stream.write_all(b"\n")?;
    let mut line = String::new();
    if let Err(error) = BufReader::new(stream).read_line(&mut line) {
        if matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ) {
            bail!("Mumbl did not answer within 30 seconds. Restart Mumbl if it stays stuck.")
        }
        line.clear();
    }
    serde_json::from_str(&line).context(
        "Mumbl closed the control connection without a response. If Mumbl was just updated, restart it.",
    )
}

fn print_response(response: ControlResponse) -> Result<()> {
    // An empty vocabulary lists nothing. Errors go to stderr so a redirected
    // `vocabulary export` never saves one as CSV.
    if response.ok {
        if !response.message.is_empty() {
            println!("{}", response.message);
        }
        return Ok(());
    }
    eprintln!("{}", response.message);
    bail!("command failed")
}

fn launch_mumbl() -> Result<()> {
    let current = std::env::current_exe()?;
    let sibling = current.parent().map(|parent| parent.join("mumbl"));
    let executable = sibling
        .filter(|path| path.is_file())
        .unwrap_or_else(|| "mumbl".into());
    let mut command = Command::new(&executable);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // `mumblctl show` may itself be run from a short-lived shell or launcher.
    // Give the GUI its own session so closing that parent does not send it SIGHUP.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
        .spawn()
        .with_context(|| format!("launch Mumbl using {}", executable.display()))?;
    Ok(())
}

fn print_doctor(report: &mumbl_platform::CapabilityReport) {
    println!("Mumbl diagnostics");
    println!("  Session: {} ({})", report.desktop, report.session_type);
    println!("  Architecture: {}", report.architecture);
    println!(
        "  Automatic delivery: {}",
        report
            .automatic_delivery
            .as_deref()
            .unwrap_or("unavailable; manual copy will be used")
    );
    println!(
        "  Voice activity detection: {}",
        if mumbl_asr::installed_vad_model().is_some() {
            "silero installed"
        } else {
            "missing (mumblctl install-model silero-vad)"
        }
    );
    println!("  Microphones:");
    for source in report.audio_sources.iter().filter(|s| !s.monitor) {
        println!(
            "    {} ({}, {})",
            source.description, source.name, source.id
        );
    }
    println!("  Commands:");
    for command in &report.commands {
        println!(
            "    {:<18} {}",
            command.name,
            if command.available {
                "available"
            } else {
                "missing"
            }
        );
    }
}

fn bind_gnome() -> Result<()> {
    let mumblctl = std::env::current_exe()?.canonicalize()?;
    let mut settings = gsettings_output(&["list-recursively"])?;
    // That listing leaves out custom shortcuts, so read those one by one.
    let paths = gsettings_output(&["get", MEDIA_KEYS, "custom-keybindings"])?;
    for path in custom_shortcut_paths(&paths) {
        if [
            "/mumbl/",
            "/mumbl-transform/",
            "/mumbl-transform-field/",
            "/mumbl-paste-last/",
        ]
        .iter()
        .any(|ours| path.ends_with(ours))
        {
            continue;
        }
        let key = format!("{MEDIA_KEYS}.custom-keybinding:{path}");
        let name = gsettings_output(&["get", &key, "name"])?;
        let binding = gsettings_output(&["get", &key, "binding"])?;
        settings.push_str(&format!(
            "custom shortcut \"{}\" [{}]\n",
            name.trim().trim_matches('\''),
            binding.trim()
        ));
    }
    for binding in [GNOME_TOGGLE, GNOME_TRANSFORM, GNOME_TRANSFORM_FIELD] {
        if let Some(owner) = binding_owner(&settings, binding) {
            bail!(
                "{binding} is already used by {owner}. Free it in GNOME Settings → Keyboard, or add a Mumbl shortcut by hand."
            );
        }
    }
    bind_gnome_shortcut(
        "mumbl",
        "Mumbl: toggle dictation",
        &format!("{} toggle", shell_quote(&mumblctl)),
        GNOME_TOGGLE,
    )?;
    bind_gnome_shortcut(
        "mumbl-transform",
        "Mumbl: transform highlighted text",
        &format!("{} transform", shell_quote(&mumblctl)),
        GNOME_TRANSFORM,
    )?;
    bind_gnome_shortcut(
        "mumbl-transform-field",
        "Mumbl: transform whole field",
        &format!("{} transform-field", shell_quote(&mumblctl)),
        GNOME_TRANSFORM_FIELD,
    )?;
    // Optional: a taken Ctrl+Alt+V must not cost the three main shortcuts.
    // GNOME may spell Ctrl as <Primary> or <Ctrl>, in either order.
    let owner = ["<Control>", "<Primary>", "<Ctrl>"]
        .iter()
        .find_map(|ctrl| {
            binding_owner(&settings, &format!("{ctrl}<Alt>v"))
                .or_else(|| binding_owner(&settings, &format!("<Alt>{ctrl}v")))
        });
    let paste_last = match owner {
        Some(owner) => {
            format!("  Paste last dictation was not added: Ctrl+Alt+V is used by {owner}.\n")
        }
        None => {
            bind_gnome_shortcut(
                "mumbl-paste-last",
                "Mumbl: paste last dictation",
                &format!("{} paste-last", shell_quote(&mumblctl)),
                GNOME_PASTE_LAST,
            )?;
            "  Ctrl+Alt+V           paste the last dictation again\n".to_owned()
        }
    };
    println!(
        "Shortcuts added:\n  Windows key+T        start/stop dictation\n  Windows key+R        transform highlighted text (selected Polish/Prompt Engineer mode)\n  Windows key+Shift+R  clean and transform the entire focused field\n{paste_last}Change them in GNOME Settings → Keyboard → Custom Shortcuts."
    );
    Ok(())
}

const MEDIA_KEYS: &str = "org.gnome.settings-daemon.plugins.media-keys";

/// The setting already bound to `binding`, from lines shaped like
/// `gsettings list-recursively` output: `<schema> <key> <value>`.
fn binding_owner(settings: &str, binding: &str) -> Option<String> {
    let quoted = format!("'{}'", binding.to_lowercase());
    let line = settings
        .lines()
        .find(|line| line.to_lowercase().contains(&quoted))?;
    let value_start = line.find(['[', '\'']).unwrap_or(line.len());
    Some(line[..value_start].trim().to_owned())
}

/// The paths in a `custom-keybindings` value such as `['/a/', '/b/']`.
fn custom_shortcut_paths(value: &str) -> Vec<&str> {
    value.split('\'').skip(1).step_by(2).collect()
}

fn gsettings_output(args: &[&str]) -> Result<String> {
    let output = Command::new("gsettings").args(args).output()?;
    if !output.status.success() {
        bail!("gsettings failed: {}", args.join(" "))
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn bind_gnome_shortcut(id: &str, name: &str, command: &str, binding: &str) -> Result<()> {
    let path = format!("/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/{id}/");
    let schema = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
    let prefix = format!("{schema}:{path}");
    let existing = Command::new("gsettings")
        .args([
            "get",
            "org.gnome.settings-daemon.plugins.media-keys",
            "custom-keybindings",
        ])
        .output()?;
    if !existing.status.success() {
        bail!("GNOME custom shortcuts are unavailable")
    }
    let raw = String::from_utf8_lossy(&existing.stdout);
    if !raw.contains(&format!("'{path}'")) {
        let trimmed = raw.trim();
        let new_value = if trimmed == "@as []" || trimmed == "[]" {
            format!("['{path}']")
        } else {
            format!("{}, '{path}']", trimmed.trim_end_matches(']').trim_end())
        };
        run_gsettings(&[
            "set",
            "org.gnome.settings-daemon.plugins.media-keys",
            "custom-keybindings",
            &new_value,
        ])?;
    }
    for (key, value) in [("name", name), ("command", command), ("binding", binding)] {
        run_gsettings(&["set", &prefix, key, &gvariant_string(value)])?;
    }
    Ok(())
}

/// `gsettings set` parses its value as GVariant text, so a command such as
/// `'/path/mumblctl' toggle` must be wrapped as one string literal.
fn gvariant_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn run_gsettings(args: &[&str]) -> Result<()> {
    let status = Command::new("gsettings").args(args).status()?;
    if !status.success() {
        bail!("gsettings failed: {}", args.join(" "))
    }
    Ok(())
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn cli_exchanges_one_command_and_response() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let command: ControlCommand = serde_json::from_str(&line).unwrap();
            assert!(matches!(command, ControlCommand::Status));
            serde_json::to_writer(
                &mut stream,
                &ControlResponse {
                    ok: true,
                    message: "Idle: Ready".into(),
                    phase: Some(mumbl_core::SessionPhase::Idle),
                },
            )
            .unwrap();
            stream.write_all(b"\n").unwrap();
        });
        let response = exchange(&socket, &ControlCommand::Status).unwrap();
        server.join().unwrap();
        assert!(response.ok);
        assert_eq!(response.phase, Some(mumbl_core::SessionPhase::Idle));
        assert_eq!(response.message, "Idle: Ready");
    }

    #[test]
    fn cli_explains_an_app_that_closes_without_answering() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        // What a Mumbl from before this change does with a command it lacks.
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
        });
        let error = exchange(&socket, &ControlCommand::PasteLast).unwrap_err();
        server.join().unwrap();
        assert!(format!("{error:#}").contains("restart it"), "{error:#}");
        assert!(!format!("{error:#}").contains("not running"), "{error:#}");
    }

    #[test]
    fn parses_vocabulary_subcommands() {
        let parse = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|&a| a.into()).collect();
            vocabulary_command(&args).map(|c| serde_json::to_string(&c).unwrap())
        };
        assert_eq!(
            parse(&["list"]).unwrap(),
            r#"{"command":"vocabulary_list"}"#
        );
        assert_eq!(
            parse(&["add", "NeMo", "--sounds-like", "nemo, neemo"]).unwrap(),
            r#"{"command":"vocabulary_add","term":"NeMo","sounds_like":["nemo","neemo"]}"#
        );
        assert_eq!(
            parse(&["remove", "NeMo"]).unwrap(),
            r#"{"command":"vocabulary_remove","term":"NeMo"}"#
        );
        assert_eq!(
            parse(&["export"]).unwrap(),
            r#"{"command":"vocabulary_export"}"#
        );
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("vocabulary.csv");
        std::fs::write(&file, "NeMo,nemo\n").unwrap();
        assert_eq!(
            parse(&["import", file.to_str().unwrap()]).unwrap(),
            r#"{"command":"vocabulary_import","csv":"NeMo,nemo\n"}"#
        );
        assert!(parse(&["import", "/nonexistent/vocabulary.csv"]).is_err());
        assert!(parse(&["add"]).is_err());
        assert!(parse(&["add", "NeMo", "--sounds-like"]).is_err());
    }

    #[test]
    fn parses_settings_subcommands() {
        let parse = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|&a| a.into()).collect();
            settings_command(&args).map(|c| serde_json::to_string(&c).unwrap())
        };
        assert_eq!(
            parse(&["list", "--json"]).unwrap(),
            r#"{"command":"settings_list","json":true}"#
        );
        assert_eq!(
            parse(&["get", "language"]).unwrap(),
            r#"{"command":"settings_get","key":"language"}"#
        );
        assert_eq!(
            parse(&["set", "language", "de"]).unwrap(),
            r#"{"command":"settings_set","key":"language","value":"de"}"#
        );
        assert!(parse(&["set", "language"]).is_err());
        assert!(parse(&["get"]).is_err());
    }

    #[test]
    fn parses_model_subcommands() {
        let parse = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|&a| a.into()).collect();
            model_command(&args).map(|c| serde_json::to_string(&c).unwrap())
        };
        assert_eq!(
            parse(&["list"]).unwrap(),
            r#"{"command":"model_list","json":false}"#
        );
        assert_eq!(
            parse(&["list", "--json"]).unwrap(),
            r#"{"command":"model_list","json":true}"#
        );
        assert_eq!(
            parse(&["use", "tiny.en"]).unwrap(),
            r#"{"command":"model_use","name":"tiny.en"}"#
        );
        assert_eq!(
            parse(&["remove", "parakeet"]).unwrap(),
            r#"{"command":"model_remove","name":"parakeet"}"#
        );
        assert!(parse(&["use"]).is_err());
        assert!(parse(&["list", "--yaml"]).is_err());
    }

    #[test]
    fn finds_the_gnome_setting_that_owns_a_shortcut() {
        let settings = "org.gnome.desktop.wm.keybindings switch-input-source-backward ['<Shift><Super>space']\n\
                        org.gnome.desktop.wm.keybindings switch-applications ['<Super>Tab', '<Alt>Tab']\n";
        assert_eq!(
            binding_owner(settings, "<Shift><Super>space").as_deref(),
            Some("org.gnome.desktop.wm.keybindings switch-input-source-backward")
        );
        // `<Super>Tab` must not count as `<Super>t`.
        assert_eq!(binding_owner(settings, "<Super>t"), None);
        let custom = "custom shortcut \"Launch notes\" ['<Super>r']\n";
        assert_eq!(
            binding_owner(custom, "<Super>r").as_deref(),
            Some("custom shortcut \"Launch notes\"")
        );
    }

    #[test]
    fn reads_custom_shortcut_paths() {
        assert_eq!(
            custom_shortcut_paths("['/a/custom0/', '/a/mumbl/']\n"),
            ["/a/custom0/", "/a/mumbl/"]
        );
        assert!(custom_shortcut_paths("@as []").is_empty());
    }

    #[test]
    fn gsettings_values_are_single_gvariant_strings() {
        assert_eq!(
            gvariant_string("'/home/me/mumblctl' toggle"),
            "\"'/home/me/mumblctl' toggle\""
        );
        assert_eq!(gvariant_string(r#"a"b\c"#), r#""a\"b\\c""#);
    }

    #[test]
    fn gnome_shortcut_command_quotes_apostrophes_in_paths() {
        assert_eq!(
            shell_quote(Path::new("/tmp/user's mumblctl")),
            "'/tmp/user'\\''s mumblctl'"
        );
    }
}
