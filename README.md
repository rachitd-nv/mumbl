# Mumbl

Mumbl is an offline-first voice dictation application for GNOME and KDE. A tiny dash rests at the bottom of the screen, expands into a live microphone waveform while you hold it with the mouse or hold **Windows-logo key + Ctrl**, shows a compact processing animation after release, and collapses after delivery. Linux calls the Windows-logo key `Super`. Wayland needs an optional keyboard-access setup for this chord. Speech recognition runs locally with Whisper or Parakeet after the initial model download.

## Current support

- Linux x86-64
- PulseAudio or PipeWire's PulseAudio compatibility service
- X11 hold-to-talk through a native global key grab, with target-preserving paste through `xclip` + `xdotool`
- Wayland Super + Ctrl hold-to-talk after [opt-in keyboard access](docs/user-guide.md#enable-wayland-hold-to-talk)
- Wayland automatic paste when `wl-copy` + `wtype` work in the compositor, or through the Remote Desktop portal on GNOME and KDE
- Clipboard fallback when automatic paste is unavailable
- Native Rust desktop window on X11 and Wayland

GNOME/KDE Wayland behavior must be certified on each declared OS release. Run `mumblctl doctor` to see what the current machine supports. Mumbl pastes each completed dictation automatically where supported. It never presses Enter.

## Build and run

For a fresh Debian or Ubuntu x86-64 desktop, run the user-local installer from the checkout. It installs missing system packages, bootstraps the pinned Rust toolchain if needed, builds the app, downloads the default speech model and the Silero silence filter, and starts Mumbl in a graphical session:

```bash
./scripts/install-user.sh
```

It needs network access for the initial package, toolchain, and model downloads. It requests `sudo` for system packages; run the script as your desktop user. On other Linux distributions, install the equivalents of the packages listed in `scripts/install-user.sh` and the Rust toolchain from `rust-toolchain.toml` before building manually.

For a manual build, prerequisites are Rust 1.95.0, C/C++ build tools, CMake, clang/libclang, PulseAudio utilities (`parec`, `pactl`), `curl`, and the clipboard and paste helpers for your desktop.

```bash
cargo build --release --workspace
target/release/mumblctl doctor
target/release/mumblctl install-model   # Parakeet Unified English and the Silero silence filter
target/release/mumblctl show
```

The idle dash appears near the bottom of the active monitor. Hold the left mouse button on the dash while speaking and release it to transcribe, or use **Windows-logo key + Ctrl** the same way on X11 or on Wayland after enabling keyboard access. Wayland sessions can also use the dash or a desktop-configured toggle shortcut. The first launch opens a full-window onboarding that checks the microphone, downloads the speech model and has you type one end-of-day job and say two more (`mumblctl setup` replays it). Right-click the dash or launch **Mumbl** from the application menu to open Settings. **Dictation** brings the microphone, speech model, language and transcription timing options together. Select the current speech model to compare models. Open the **…** menu beside an installed model to verify or repair it. The local model worker is preloaded in the background, and installed builds start automatically when you sign in. In another terminal you can also use the control commands:

```bash
target/release/mumblctl toggle
target/release/mumblctl status
target/release/mumblctl cancel
```

To test insertion without recording, run `mumblctl test-insert "Mumbl insertion test"` and focus a disposable text field during the three-second countdown. The test attempts to paste into the field focused at the end of the countdown.

On GNOME, `mumblctl bind-gnome` creates a Windows-logo key + `T` dictation toggle shortcut and a Windows-logo key + `R` shortcut for `mumblctl transform`, which rewrites the highlighted text with the selected Polish or Prompt Engineer mode. It only changes GNOME settings when explicitly invoked. On KDE, add a global shortcut that runs the absolute path to `mumblctl toggle`.

Run the installer again after `git pull` to update. If you already have a saved profile, the installer skips model downloads and keeps your selection. You can download or repair models under **Settings → Dictation → Speech model**. The installer restarts a running Mumbl so the new build takes effect immediately.

Both the user-local installer and the Debian package install the same Mumbl launcher icon in scalable SVG and 256-pixel PNG formats. The desktop app also embeds the PNG for its windows.

Finished phrases are recognised during natural pauses while you are still speaking, so after release only the last phrase remains to process. This can be turned off with **Transcribe while recording** in **Settings → Dictation** to transcribe the whole recording at once. With the Silero voice activity model, which is installed with any speech model, the worker also trims leading and trailing silence and returns nothing for silent recordings instead of guessing.

The app stores settings under `$XDG_CONFIG_HOME/mumbl`, models under `$XDG_DATA_HOME/mumbl/models`, and its control socket and temporary audio under `$XDG_RUNTIME_DIR/mumbl`. When `XDG_RUNTIME_DIR` is unset, Mumbl uses `mumbl-<uid>/mumbl` under the temporary directory (normally `/tmp`). Both fallback directories must be real directories owned by your user. Mumbl sets their permissions to `0700` and creates each recording with mode `0600`.

Mumbl removes the temporary file's directory entry before recording starts. The local speech worker reads the audio through `/proc/<pid>/fd`. If Mumbl exits unexpectedly, Linux stops `parec` and releases the audio when the last file handle closes.

Open **History** to search or copy recent transcripts. By default, they disappear when you quit. **Keep transcripts after quitting** saves up to 500 entries in `$XDG_DATA_HOME/mumbl/history.jsonl` (readable only by you). A recording qualifies only if history is enabled when it starts and when it finishes. Turning this off clears History, including saved copies. Audio snippets have a separate setting under **Audio**.

## Safety behavior

- One active recording; it stops automatically at 30 minutes and what you said is still transcribed.
- Selectable microphone with live recording-level feedback.
- New profiles use [Parakeet Unified English](https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf) (731 MB), which runs locally with [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp). For other languages, choose Whisper Turbo Q5 under **Dictation → Speech model**. Upgrades preserve your saved model and language.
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
./scripts/test-install-user.sh
./scripts/test-package.sh
```

With `espeak` and the corresponding models installed, run `./scripts/test-worker-smoke.sh` for Parakeet and `./scripts/test-worker-smoke.sh whisper` for Whisper Turbo Q5.

Release builds always include both CPU workers. Each engine can also build a separate GPU worker. Parakeet CUDA builds target the build machine’s GPU and require the matching CUDA Toolkit, cuBLAS and NVML development headers. The default backend tries the GPU worker when `nvidia-smi -L` succeeds within 5 seconds and falls back to CPU if startup fails. Parakeet tests its GPU with one second of silence before reporting readiness. In automatic mode it also retries a failed GPU transcription on the CPU. Set `MUMBL_ASR_BACKEND=vulkan` to request an installed Vulkan worker on a non-NVIDIA system.

Desktop paste and shortcut certification still requires the sessions listed in [the compatibility record](docs/compatibility.md).

See [the build plan](docs/build-plan.md), [architecture audit](docs/linux-dictation-audit.md), [compatibility record](docs/compatibility.md), and [design system](docs/design-system.md).
