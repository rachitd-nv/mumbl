# Compatibility record

This file separates observed results from intended support. A blank or proposed row is not certification.

## Current development host

- Date: 21 September 2026
- OS/kernel: Ubuntu 22.04 host, Linux 6.8.0-138-generic, x86-64
- Desktop/session: Ubuntu GNOME, X11
- Audio server reported by `pactl`: PulseAudio 15.99.1
- Detected real microphone sources: 3
- Available delivery path: `xclip` clipboard plus `xdotool` paste
- Build: workspace compiles on Rust 1.95.0
- Formatting, Clippy with warnings denied, unit and documentation tests: passed
- `mumblctl doctor`: passed and correctly identified the session, audio sources, helper commands, and X11 adapter
- Microphone process start, state reporting, cancellation, process termination, and protected raw-file cleanup: passed with the default hardware source
- Local inference: passed through the real worker IPC protocol with the integrity-checked `small.en` model, five-candidate beam search, and generated English speech containing Kubernetes, PostgreSQL, TypeScript, the number 42, and punctuation
- Native UI startup, control socket, normal window shutdown, and stale socket cleanup: passed
- Bottom-overlay placement on the monitor containing the focused window: passed on the two-monitor X11 host
- Idle dash, amplitude waveform, processing animation, automatic collapse, and click-to-settings resizing: passed by rendered-state inspection
- Overlay launch without focus theft: passed; the previously active application remained focused
- Global Windows-logo key + Ctrl press/release detection: passed with X11 keyboard-state injection after the 0.4.2 shortcut reversion
- Idle, recording, and processing horizontal centering: passed with a measured 0-pixel center error in every state
- Press → recording and release → local transcription state transitions: passed
- Original target-window restoration and automatic paste attempt: passed on X11
- User-local installation into isolated XDG directories: passed
- Debian package structure and runtime linked-library resolution: passed
- Actual spoken microphone-to-text quality: pending a human interactive test
- Full application paste matrix: pending 200-attempt certification runs
- GNOME Wayland: overlay runs through XWayland so it keeps its bottom-centre placement and dock hints (verified 2026-09-22); paste and hold-to-talk still need the Wayland paths
- KDE Plasma Wayland: untested on this host

## Certification matrix

| Environment | Native editor | Browser | Electron editor | Terminal/manual | Permissions restart/reboot |
|---|---|---|---|---|---|
| Ubuntu 24.04 GNOME Wayland | Untested | Untested | Untested | Untested | Untested |
| Kubuntu 24.04 Plasma Wayland | Untested | Untested | Untested | Untested | Untested |
| Development host GNOME X11 | Pending | Pending | Pending | Pending | Pending |

Record the exact image, desktop, compositor, portal backend, app version, session type, and result for every certification run. Do not convert a pending row to supported from a VM-only result.

## Desktop test procedure

Use a physical machine in each declared desktop session. Keep the app and target version fixed for a run, and save an environment record with the OS image, desktop/compositor, X11 or Wayland session, portal backend, Mumbl build, model, microphone, and available paste helpers. Run `mumblctl doctor` and record its output before testing.

For each matrix cell above, focus a disposable text field and first run `mumblctl test-insert "Mumbl insertion test"`. Then dictate short, long, non-ASCII, and multiline text. Count an attempt as successful only when the exact text appears once in the intended field. Record missing text, wrong-field text, duplicate text, and manual fallback separately. Test a native Wayland target and an XWayland target separately where both exist. For terminals on X11, a single-line dictation passes when it appears once at the prompt. Multiline text, and a single line ending in a line break, pass when they land only on the clipboard, focus stays where it was, and nothing runs. Use manual mode for terminals on Wayland.

Exercise the failure cases that affect delivery: change focus during transcription, copy something else while transcription runs, hold shortcut modifiers through release, cancel after stopping, deny or revoke a permission, and restart Mumbl and the target app. Test microphone mute and disconnect separately. For any failure, confirm the transcript remains available to copy from Overview and no automatic retry inserts it later.

Log each attempt with the following fields (omit dictated content if it is sensitive):

| Date | Environment and build | Target app/version | Session and helper | Scenario | Attempts | Exact intended insertions | Wrong target | Duplicates | Manual fallbacks | Notes |
|---|---|---|---|---|---:|---:|---:|---:|---:|---|
| | | | | | | | | | | |

Run at least 200 attempts per desktop/application pair before claiming the proposed insertion reliability target. Report the numerator and denominator, including failures; a passing fixed-text smoke test alone does not certify a cell.
