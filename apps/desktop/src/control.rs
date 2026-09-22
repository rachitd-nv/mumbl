//! The Unix-socket control server behind `mumblctl`.

use crate::session::{Shared, lock};
use anyhow::{Result, bail};
use eframe::egui;
use mumbl_core::{ControlCommand, ControlResponse};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    sync::{Arc, atomic::Ordering},
    thread,
};

pub(crate) fn start_control_server(shared: Arc<Shared>) -> Result<()> {
    mumbl_platform::ensure_runtime_dir()?;
    let socket = mumbl_platform::socket_path();
    if socket.exists() {
        if UnixStream::connect(&socket).is_ok() {
            bail!("another Mumbl instance is already running")
        }
        fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    }
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let shared = shared.clone();
            thread::spawn(move || {
                let _ = handle_client(stream, shared);
            });
        }
    });
    Ok(())
}

pub(crate) fn handle_client(mut stream: UnixStream, shared: Arc<Shared>) -> Result<()> {
    let mut line = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut line)?;
    let command: ControlCommand = serde_json::from_str(&line)?;
    let result = match command {
        ControlCommand::Toggle => shared.toggle(),
        ControlCommand::Start => shared.start_recording(),
        ControlCommand::Stop => shared.stop_recording(),
        ControlCommand::Cancel => {
            shared.cancel();
            Ok(())
        }
        ControlCommand::CopyLast => shared.copy_last(),
        ControlCommand::Show => {
            shared.show_settings_requested.store(true, Ordering::SeqCst);
            if let Some(ctx) = lock(&shared.context).as_ref() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.request_repaint();
            }
            Ok(())
        }
        ControlCommand::Status => Ok(()),
    };
    let phase = lock(&shared.machine).phase();
    let response = match result {
        Ok(()) => ControlResponse {
            ok: true,
            message: format!("{phase:?}: {}", lock(&shared.status)),
            phase: Some(phase),
        },
        Err(error) => ControlResponse {
            ok: false,
            message: format!("{error:#}"),
            phase: Some(phase),
        },
    };
    serde_json::to_writer(&mut stream, &response)?;
    stream.write_all(b"\n")?;
    Ok(())
}
