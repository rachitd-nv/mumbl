# Test coverage and remaining validation

## Automated checks

`cargo test --workspace` covers the session state machine and text rules, audio chunking and capture cleanup, worker request ranges and IPC, model download integrity, delivery cancellation and fallback, control-socket messages, and transcript history retention and file behavior. `scripts/test-package.sh` builds a release package and inspects its binaries, launchers, icons, metadata, and optional accelerator workers. CI runs these checks with formatting, strict Clippy, and shell syntax validation.

`scripts/test-worker-smoke.sh` is an optional real-model check. It requires the default Parakeet model, `espeak`, and Python 3. It synthesizes a short utterance, runs the release CPU worker, and verifies the startup and transcription IPC responses. The test expects a nonempty transcript even with a reserved vocabulary term, then no text for two short noise-only chunks. Run `scripts/test-worker-smoke.sh whisper` after `mumblctl install-model large-v3-turbo-q5_0` to check the Whisper worker. With that model and `espeak` installed, `cargo test -p mumbl-whisper-worker -- --ignored no_language` checks that automatic language detection transcribes Spanish and German speech in their own language and keeps a language detected from at least 3 s of speech for the rest of that dictation.

## Gaps requiring a desktop or clean install environment

| Area | Required validation | Current state |
|---|---|---|
| GNOME and KDE text delivery | Exact intended insertion, wrong-target and duplicate detection across native apps, browsers, Electron editors, and terminals with multiline clipboard fallback. Include focus and clipboard changes during processing. | Procedure and recording table in [compatibility.md](compatibility.md); certification cells remain untested. |
| Shortcuts and permissions | Physical press/release, multi-keyboard changes, lock/unlock, revoke/regrant, restart, and reboot on X11 and Wayland. | Pure Wayland chord tracking is unit tested; compositor and device behavior are not certified. |
| Real microphone quality | Device selection, mute, disconnect, Bluetooth, suspend/resume, accents, noise, names, and numbers. | Fake capture lifecycle and synthetic segmenter tests pass. `MUMBL_AUDIO_FIXTURE=<raw s16le 16 kHz mono file>` replaces the microphone in real time for the app and for the ignored `audio_fixture_env_replaces_the_microphone` test; real microphones are still checked by hand. |
| Install and upgrade | User-local install and `.deb` install, upgrade, and removal on fresh supported images; check runtime libraries and user-data preservation. | Package contents are tested; clean-system behavior is pending. |
| Latency and resource budget | Release-to-text p95, cold/warm model load, memory, idle CPU, and model-specific quality on reference hardware. | Cleanup microbenchmark is manual; no published end-to-end distributions. |

The automated suite cannot certify compositor permissions, application receipt of a paste shortcut, microphone routing, or speech accuracy. Keep those cells untested until observed on the declared systems.
