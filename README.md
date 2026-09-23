# Mumbl

Mumbl is an offline-first voice dictation application for GNOME and KDE. A tiny dash rests at the bottom of the screen, expands into a live microphone waveform while you hold it with the mouse or hold **Windows-logo key + Ctrl**, shows a compact processing animation after release, and collapses after delivery. Linux calls the Windows-logo key `Super`. Wayland needs an optional keyboard-access setup for this chord. Speech recognition runs locally with Whisper after the initial model download.

## Current support

- Linux x86-64
- PulseAudio or PipeWire's PulseAudio compatibility service
- X11 hold-to-talk through a native global key grab, with target-preserving paste through `xclip` + `xdotool`
- Wayland Super + Ctrl hold-to-talk after [opt-in keyboard access](docs/user-guide.md#enable-wayland-hold-to-talk)
- Wayland automatic paste when `wl-copy` + `wtype` work in the compositor
- Safe manual-copy mode everywhere a supported clipboard command is available
- Native Rust desktop window on X11 and Wayland

GNOME/KDE Wayland behavior must be certified on each declared OS release. Run `mumblctl doctor` to see what the current machine supports. Automatic delivery is enabled by default when a supported delivery path is available and never presses Enter.

## Build and run

Prerequisites: Rust 1.85 or newer, C/C++ build tools, CMake, clang/libclang, PulseAudio utilities (`parec`, `pactl`), `curl`, and the desktop helpers for the desired delivery mode.

```bash
cargo build --release --workspace
target/release/mumblctl doctor
target/release/mumblctl install-model large-v3-turbo-q5_0
target/release/mumblctl install-model silero-vad   # optional: trims silence, avoids false phrases
target/release/mumblctl show
```

The idle dash appears near the bottom of the active monitor. Hold the left mouse button on the dash while speaking and release it to transcribe, or use **Windows-logo key + Ctrl** the same way on X11 or on Wayland after enabling keyboard access. Wayland sessions can also use the dash, the Settings controls, or a desktop-configured toggle shortcut. Right-click the dash or launch **Mumbl** from the application menu to open its separate Settings window. The local model worker is preloaded in the background, and installed builds start automatically when you sign in. In another terminal you can also use the control commands:

```bash
target/release/mumblctl toggle
target/release/mumblctl status
target/release/mumblctl cancel
```

To verify the desktop insertion adapter without recording, focus a disposable text field and run `mumblctl test-insert "Mumbl insertion test"`. It waits three seconds before attempting the paste.

On GNOME, `mumblctl bind-gnome` creates a Windows-logo key + `Shift+Space` toggle shortcut. It only changes GNOME settings when explicitly invoked. On KDE, add a global shortcut that runs the absolute path to `mumblctl toggle`.

For a user-local installation:

```bash
./scripts/install-user.sh
```

On Debian/Ubuntu the script installs any missing build tools and desktop helpers with a single `sudo apt-get` prompt, downloads the default and Silero models if they are not already present, and restarts a running Mumbl so the new build takes effect immediately. Run it again after `git pull` to update.

Both the user-local installer and the Debian package install the same Mumbl launcher icon in scalable SVG and 256-pixel PNG formats. The desktop app also embeds the PNG for its windows.

Finished phrases are recognised during natural pauses while you are still speaking, so after release only the last phrase remains to process. This can be turned off with **Transcribe while recording** on the Audio page of Settings to transcribe the whole recording at once. With the optional Silero voice activity model installed, the worker also trims leading and trailing silence and returns nothing for silent recordings instead of guessing.

The app stores settings under `$XDG_CONFIG_HOME/mumbl`, models under `$XDG_DATA_HOME/mumbl/models`, and its protected control socket/temporary audio under `$XDG_RUNTIME_DIR/mumbl`. Temporary audio is deleted after recognition or cancellation. Transcript history is not persisted.

## Safety behavior

- One active recording, with a 120-second limit.
- Selectable microphone with live recording-level feedback.
- Seven local recognition profiles: Best (compact) (`large-v3-turbo-q5_0`, the default and recommended profile), Fast (`tiny.en`), Balanced (`base.en`), Accurate (`small.en`), Precise (`medium.en`), Best (faster) (`large-v3-turbo`), and Best (accuracy) (`large-v3`). The three Best profiles recognise any language; the others are English-only.
- Ordered literal phrase replacements while retaining the raw transcript.
- Cancellation invalidates the session so late worker results cannot paste.
- The raw transcript is retained in memory separately from cleaned text.
- Automatic delivery reports an attempt; arbitrary third-party apps cannot provide reliable receipt acknowledgement.
- Unknown or unsupported delivery paths fall back to a recoverable transcript.
- Local mode never silently changes to cloud processing.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

See [the build plan](docs/build-plan.md), [architecture audit](docs/linux-dictation-audit.md), and [compatibility record](docs/compatibility.md).
