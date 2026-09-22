use anyhow::{Context, Result, bail};
use flow_core::{ControlCommand, ControlResponse};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("doctor") => {
            let report = flow_platform::doctor();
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
                .unwrap_or(flow_asr::DEFAULT_MODEL);
            let path = flow_asr::install_model(name)?;
            println!("Installed {name} at {}", path.display());
        }
        Some("bind-gnome") => bind_gnome()?,
        Some("test-insert") => {
            let text = args.get(2).context("usage: flowctl test-insert TEXT")?;
            eprintln!("Focus the intended text field. Inserting in 3 seconds…");
            std::thread::sleep(std::time::Duration::from_secs(3));
            println!("Delivery result: {:?}", flow_platform::deliver_text(text)?);
        }
        Some("toggle") => send(ControlCommand::Toggle)?,
        Some("start") => send(ControlCommand::Start)?,
        Some("stop") => send(ControlCommand::Stop)?,
        Some("cancel") => send(ControlCommand::Cancel)?,
        Some("show") => send(ControlCommand::Show)?,
        Some("status") => send(ControlCommand::Status)?,
        Some("copy-last") => send(ControlCommand::CopyLast)?,
        _ => {
            println!(
                "flowctl <doctor [--json]|install-model [NAME|silero-vad]|bind-gnome|test-insert TEXT|toggle|start|stop|cancel|show|status|copy-last>"
            );
        }
    }
    Ok(())
}

fn send(command: ControlCommand) -> Result<()> {
    let socket = flow_platform::socket_path();
    if matches!(command, ControlCommand::Show) {
        // A desktop relaunch briefly leaves either a stale socket or a server
        // that accepts a connection just before exiting. Wait for an existing
        // replacement first, then launch once and require a complete response.
        for _ in 0..10 {
            if let Ok(response) = stable_show_exchange(&socket, &command) {
                return print_response(response);
            }
            thread::sleep(Duration::from_millis(75));
        }
        launch_flow()?;
        for _ in 0..80 {
            if let Ok(response) = stable_show_exchange(&socket, &command) {
                return print_response(response);
            }
            thread::sleep(Duration::from_millis(50));
        }
        bail!("Flow Linux was launched but did not become ready to accept commands")
    }

    let response = exchange(&socket, &command).with_context(|| {
        format!(
            "Flow Linux is not running. Start it from the application menu, run `flow-linux`, or run `flowctl show` (socket: {})",
            socket.display()
        )
    })?;
    print_response(response)
}

fn stable_show_exchange(socket: &Path, command: &ControlCommand) -> Result<ControlResponse> {
    let response = exchange(socket, command)?;
    thread::sleep(Duration::from_millis(150));
    exchange(socket, &ControlCommand::Status)?;
    Ok(response)
}

fn exchange(socket: &Path, command: &ControlCommand) -> Result<ControlResponse> {
    let mut stream = UnixStream::connect(socket)?;
    serde_json::to_writer(&mut stream, &command)?;
    stream.write_all(b"\n")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str(&line)
        .context("Flow Linux closed the control connection without a response")
}

fn print_response(response: ControlResponse) -> Result<()> {
    println!("{}", response.message);
    if !response.ok {
        bail!("command failed")
    }
    Ok(())
}

fn launch_flow() -> Result<()> {
    let current = std::env::current_exe()?;
    let sibling = current.parent().map(|parent| parent.join("flow-linux"));
    let executable = sibling
        .filter(|path| path.is_file())
        .unwrap_or_else(|| "flow-linux".into());
    let mut command = Command::new(&executable);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // `flowctl show` may itself be run from a short-lived shell or launcher.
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
        .with_context(|| format!("launch Flow Linux using {}", executable.display()))?;
    Ok(())
}

fn print_doctor(report: &flow_platform::CapabilityReport) {
    println!("Flow Linux diagnostics");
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
        if flow_asr::installed_vad_model().is_some() {
            "silero installed"
        } else {
            "missing (flowctl install-model silero-vad)"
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
    let flowctl = std::env::current_exe()?.canonicalize()?;
    let path = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/flow-linux/";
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
    if !raw.contains(path) {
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
    run_gsettings(&["set", &prefix, "name", "Flow Linux: toggle dictation"])?;
    run_gsettings(&[
        "set",
        &prefix,
        "command",
        &format!("{} toggle", shell_quote(&flowctl)),
    ])?;
    run_gsettings(&["set", &prefix, "binding", "<Super><Shift>space"])?;
    println!("Bound Windows key+Shift+Space to toggle dictation. Use GNOME Settings to change it.");
    Ok(())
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
