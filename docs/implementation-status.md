# Implementation status

## Completed in 0.5.3

- Automatic GPU-worker selection in accelerator builds, with Flash Attention and a CPU fallback. The package contains both workers; this development session currently reports CUDA runtime error 999, so startup correctly selects CPU inference.
- Worker startup handshake so a failed accelerator transparently falls back before dictation begins.
- Mouse push-to-talk on the idle dash and a separate opaque Settings window opened from right-click, `mumblctl show`, or the application launcher.

- Whisper `large-v3-turbo-q5_0` default (Whisper Turbo Q5, recommended in Settings) with beam-search decoding and an eight-thread inference worker.
- Three multilingual Whisper models in the comparison view and four English-only profiles under **More models**, with verified background downloads, worker reload and removal of unused models.
- Human-readable microphone descriptions and explicit display of the system-default device.

- Native Rust desktop application for X11 and Wayland-capable environments.
- Minimal idle dash that expands into a microphone-amplitude waveform during recording, switches to a pulsing processing pill, and collapses after delivery.
- Compact borderless bottom overlay with X11 hold-to-talk on the **Windows-logo key + Ctrl** chord, driven by XInput2 raw events (no idle polling); the same thread ends mouse hold-to-talk on button release anywhere on screen.
- Model-worker prewarming, notification-free state feedback, and desktop-session autostart.
- Repeated post-resize centering to keep every overlay state anchored to the monitor midpoint.
- Focus-target capture at recording start and target restoration before automatic paste.
- Sentence capitalization, terminal punctuation, and pause-derived paragraph breaks.
- Offline microphone capture at 16 kHz mono through PulseAudio/PipeWire compatibility.
- Persistent, isolated whisper.cpp inference worker with one retry after worker failure.
- Integrity-checked and atomically installed Whisper models.
- Session state machine, one-recording rule, 120-second bound, cancellation invalidation, and late-result suppression.
- Microphone selection and live input-level feedback.
- Raw/clean transcript separation and ordered literal phrase replacements.
- Manual copy by default; capability-aware automatic clipboard paste when enabled.
- Last-result recovery in process memory and no persistent transcript history.
- Protected per-user runtime directory, control socket, and temporary audio files.
- `mumblctl` diagnostics, recording controls, detached app launch through `mumblctl show`, GNOME shortcut installer, and delayed insertion test.
- Native launcher, user-local installer, Debian package builder, icon, CI, and compatibility record.

## Evidence collected

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- Release build for all workspace binaries
- Real model download with host-provided SHA-256 verification
- Real offline transcription through the worker IPC protocol
- Native UI startup and clean Alt+F4 shutdown
- Visual UI verification with embedded fonts enabled
- App control socket start/status/cancel behavior
- Microphone capture process cancellation and temporary-file cleanup
- Isolated user-local installation and diagnostics
- Debian metadata/content inspection and missing-library check

## Release blockers before public support claims

- Run the documented application paste matrix on Ubuntu 24.04 GNOME Wayland and Kubuntu 24.04 Plasma Wayland.
- Perform human microphone tests covering device selection, disconnect, mute, suspend/resume, accents, noise, names, numbers, and developer terminology.
- Complete 200 insertion attempts per desktop/application pair before using the proposed reliability target.
- Test clean `.deb` install, upgrade, and uninstall on fresh target images.
- Review third-party source and model notices for public distribution.

Optional cloud processing remains a separate milestone because no provider, retention policy, credentials model, or budget has been selected. Local operation has no cloud dependency.
