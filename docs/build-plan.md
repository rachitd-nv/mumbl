# Flow for Linux — implementation plan

Status: ready to begin the feasibility milestone. No application implementation has started.

This plan turns the [research audit](linux-dictation-audit.md) into an ordered build backlog. Technical evidence and primary-source links are in that audit. Choices below are implementation decisions and provisional budgets, not additional compatibility or benchmark claims.

## 1. Product commitment

Build a native Linux application that lets a user invoke a shortcut, speak, stop, and place faithful text into a supported application. Make setup, recording state, privacy, and recovery understandable.

**Confirmed:** Ubuntu/GNOME and KDE are the priority desktops; dictation works offline after model download; cloud processing is optional and explicitly enabled.

**Release sequence:** first an offline developer alpha, then a tested offline pilot, then an optional cloud release. Cloud-ready interfaces are part of the initial architecture; a functioning cloud integration has its own milestone and must not be advertised before that milestone passes.

**Success:** users can complete repeated dictations without losing text, accidental submission, surprise network processing, or fragile setup. The release names the desktop/app combinations actually tested.

**First-release scope:** toggle recording; conditional hold-to-talk; microphone selection; recording feedback; local transcription; raw text and conservative cleanup; user-defined phrase replacements; model management; cancellation; last-result recovery while the process is running; manual copy/paste fallback; settings; redacted diagnostics; an installable package.

**Deferred:** meeting transcription, speaker diarization, automatic screen context, autonomous commands, mandatory accounts, synchronization, full rewrite assistance, universal Linux support, and a custom speech model.

## 2. Decisions we can build against

- **UI:** Rust + GTK4. Use ordinary GTK widgets initially; add libadwaita only if its interaction patterns justify the extra dependency. Validate keyboard navigation and appearance on KDE as well as GNOME.
- **Application lifecycle:** one per-user application process owns the GTK shell and session core, with module boundaries between them. Closing settings leaves an active background application only when explicitly enabled. A launcher and `flowctl` always provide a route back to controls. Do not require a tray extension.
- **Inference:** a separate, long-lived child worker wraps pinned whisper.cpp. Keep models warm during active use, with configurable idle unload. A worker crash must not terminate controls or lose an already produced transcript.
- **Audio:** GStreamer through a PulseAudio-compatible source, with conversion into the model's required PCM format. Initially support one microphone and one recording at a time.
- **Desktop integration:** capability-probed portals first; separate X11 adapter when needed; explicit manual delivery when automatic insertion is unavailable. No root daemon or blanket input-device access in the default install.
- **IPC:** session D-Bus for `flowctl` and single-instance control; inherited pipes with bounded framed messages between app and worker. No network listener for local operation.
- **State:** small versioned configuration file and model manifest/cache. Keep the last completed transcript in memory until replaced, cleared, or the app exits. Persistent history is deferred and off by default if added.
- **Text cleanup:** predictable whitespace normalization and explicit replacements. Preserve raw output. No hidden LLM dependency and no promise of Wispr-equivalent rewriting in the offline alpha.
- **Packaging:** `.deb` first for Ubuntu and Kubuntu. KDE is a desktop, not a reason to require RPM packaging. Add RPM only when a separate RPM-based distribution becomes a supported target. Evaluate Flatpak after sandboxed integration is demonstrated.

Use a Cargo workspace and lock dependencies. Pin the Rust toolchain and inference engine revision when implementation starts, after checking their requirements against the chosen packaging baseline. Keep implementation code independent of proprietary Wispr binaries or undocumented services.

### Initial support contract

Use Ubuntu 24.04 GNOME Wayland and Kubuntu 24.04 Plasma Wayland as proposed baseline lab images. Probe Ubuntu 26.04 GNOME and the corresponding chosen Kubuntu release before expanding the certified list. Record exact image, desktop, portal backend, kernel, and audio versions. These are test selections, not a claim that required portals already work on them.

If an older target cannot deliver an acceptable automatic workflow, document that evidence and select a newer minimum for automatic mode. Continue to offer manual mode where it works. Do not label manual-copy support as automatic dictation support. X11 compatibility follows the core Wayland milestone; Sway/Hyprland and ARM64 are later work.

## 3. User flows to implement

### First launch

1. Explain local mode and its initial model download; do not require an account.
2. Detect desktop capabilities and show only usable interaction options.
3. Select and test the microphone; show live input level during this explicit test.
4. Download a model with size/progress, cancellation, checksum verification and resumable retry where practical. Provide a documented local-model import path for machines without network access.
5. Configure toggle, and hold-to-talk only where release events have been verified.
6. Run an insertion test in a designated text field. Explain any automatic-input permission at the point of use.
7. Finish with a concrete status: ready for automatic delivery, ready for manual paste, or setup needs attention.

### Normal dictation

Activation starts capture and visible/audible feedback. Stop ends capture, processes audio and displays progress. Delivery uses the selected policy. Keep the result available for copying when automatic insertion is unavailable or uncertain. Do not move focus just to display recording status.

The first launch defaults to review/manual delivery until the insertion test passes and the user enables automatic delivery. On desktop adapters without reliable target tracking, explain that automatic paste follows current focus; keep manual delivery as the default there.

### Error and recovery

Cancellation invalidates the session and discards late worker results. A microphone disconnect stops recording with an actionable error; do not silently switch microphones mid-utterance. Worker failure offers a user-controlled retry if audio remains in bounded memory. Unknown delivery outcome exposes the text without automatically replaying a paste. A cloud error never silently uploads to a different provider or changes the processing mode.

## 4. Architecture and contracts

```mermaid
flowchart LR
  CLI[flowctl / desktop shortcut] --> APP[Per-user Rust app]
  UI[GTK controls] <--> APP
  APP --> AUDIO[GStreamer capture]
  AUDIO --> PCM[Bounded PCM buffer]
  PCM --> WORKER[whisper.cpp worker]
  WORKER --> RAW[Raw transcript]
  RAW --> CLEAN[Optional rules]
  CLEAN --> DELIVER[Delivery controller]
  DELIVER --> PORTAL[Portal or X11 adapter]
  PORTAL --> TARGET[Target app]
  DELIVER --> COPY[Review and copy]
  PCM -. Explicit cloud mode, later .-> CLOUD[Cloud provider]
  CLOUD -.-> RAW
```

Core modules:

- `session`: owns state transitions, a monotonically changing session ID, cancellation, deadlines and delivery policy.
- `platform`: reports shortcut, release-event, clipboard, simulated-input and target-observation capabilities; permission denial is a first-class result.
- `audio`: enumerates devices, captures and converts samples, bounds storage, reports device and pipeline errors.
- `asr`: common recognition request/result interface; local worker transport initially, cloud implementation later.
- `text`: retains raw and transformed variants; applies ordered replacement rules with literal, deterministic behavior.
- `delivery`: returns `attempted`, `confirmed` only with actual acknowledgement, or `manual_required`; records attempts for the live session.
- `models`: versioned manifest, disk-space checks, temporary download, verification, atomic install, deletion and active-model selection.
- `diagnostics`: timings, versions and error categories without audio, transcripts, clipboard contents or secrets.

State flow: `Idle → Recording → Finalizing → Transcribing → Transforming → Ready → DeliveryAttempted → Idle`. Error and cancellation terminate that session. Retain a completed result independently from active-session state. Ignore all events whose session ID is stale. Reject a new recording while processing initially, rather than introducing an unbounded queue.

Initial resource policies: maximum 120 seconds per recording; bounded audio buffer; no always-listening pre-roll; no VAD-based early stop while the user intentionally holds recording; optional silence detection prevents obviously empty submissions. Make worker and network timeouts explicit configuration constants. Select exact timeout and model-memory budgets after the first hardware benchmark.

Delivery must never synthesize Enter. Terminal/literal mode requires explicit user selection where application detection is unavailable and defaults to review. Do not claim universal password-field detection, focus restoration or exactly-once delivery into third-party applications. Release held synthetic modifiers during cancellation/error handling. Clipboard restoration is best effort and must not overwrite newer user content.

## 5. Milestones and implementation backlog

Work proceeds in this order. Estimated durations assume one developer with relevant Linux/Rust experience. Each milestone ends in evidence and a runnable demonstration, not merely merged code.

### M0 — desktop feasibility, 1–2 weeks

**F01 — workspace and reproducible lab.** Create the Cargo skeleton, pinned toolchain, local build instructions and CI for formatting, linting and tests. Record exact GNOME/KDE lab versions and distinguish local host, VM and physical laptop results.

**F02 — capability diagnostic.** Implement `flowctl doctor` that reports session type, reachable portal interfaces/versions, audio sources and usable adapter candidates. It must work without recording, network requests or content collection.

**F03 — activation prototype.** Exercise portal shortcuts and desktop-configured `flowctl toggle`; measure press/release behavior, conflicts, cancellation and reconnection after restart.

**F04 — fixed-text insertion harness.** Use explicit test text including punctuation and non-ASCII characters. Compare portal keyboard/clipboard access and any justified alternative. Test focus changes, clipboard ownership, refusal and revocation. Do not spend this milestone on speech models or interface polish.

**F05 — baseline comparison and decision record.** Run the same short workflow against Handy and Speech Note where installable. Document the maintain-versus-reuse decision and select the supported desktop path.

**Gate:** demonstrate a workable automatic route on at least one priority desktop, a functioning manual fallback on both, and a concrete path for the second desktop. If neither automatic route works with acceptable setup, time-box a follow-up integration experiment and revise the minimum support contract before committing to UI polish. An unavailable graphical lab is an unresolved dependency, not a pass.

### M1 — reliable capture and local recognition, 2–3 weeks

**A01 — session lifecycle.** Implement state transitions, single recording, cancellation tokens, stale-result rejection and explicit progress events.

**A02 — microphone capture.** Add source selection, level meter, conversion, bounded buffer, maximum duration, silence handling and disconnect behavior.

**A03 — model lifecycle.** Add verified model download/import and deletion. Failed, interrupted or out-of-space downloads must not replace a working model.

**A04 — worker and recognition.** Implement versioned IPC handshake, warm model lifecycle, bounded input, request cancellation, timeout and worker restart. Compare base/small model candidates on CPU and choose a default using measured accuracy and latency.

**A05 — vertical slice.** Shortcut → record → local recognition → raw transcript → manual copy, then the M0 automatic route. Demonstrate with network access disabled after model installation.

**Gate:** ten consecutive complete local dictations on each priority desktop; cancellation cannot cause later insertion; a worker crash leaves the app responsive; default-model performance is documented on reference hardware.

### M2 — usable native desktop alpha, 2–3 weeks

**U01 — GTK onboarding and settings.** Implement the first-launch sequence, microphone/model selection, shortcut status, explicit automatic/manual delivery settings and diagnostics access. Support keyboard-only navigation.

**U02 — recording and recovery surfaces.** Implement recording/processing feedback without stealing focus, dismissible errors, cancel, and a last-result review/copy view. Provide controls independent of tray availability.

**U03 — text behavior.** Add raw/clean modes and explicit phrase replacements. Preserve numbers, negation, names, paths and identifiers unless the user deliberately defines a replacement. Do not remove filler words with broad regexes.

**U04 — resilient delivery.** Integrate the chosen paths on both priority desktops; handle denied permissions, uncertain outcomes, clipboard changes and app restart without automatic replay.

**Gate:** a fresh user can finish setup and dictate without a developer terminal except for a clearly documented desktop shortcut fallback. Every core operation remains accessible without a tray extension. Any unsupported automatic route is visibly labeled, not hidden behind a success state.

### M3 — packaging and release hardening, 1–2 weeks

**R01 — packages.** Build `.deb` artifacts against the declared library baseline, declare runtime dependencies, install a desktop entry/icon and keep all runtime state per-user. Verify clean install, upgrade, uninstall and preservation/removal of user data according to documented behavior.

**R02 — regression matrix.** Run the desktop/app matrix and the microphone, focus and permission scenarios below. Add focused regression tests for failures discovered; avoid snapshot tests that merely mirror implementation.

**R03 — privacy and diagnostics.** Confirm offline recognition makes no external requests; check logs and error bundles for content leakage; ensure model-download activity is distinct from dictation processing. Crash dumps can contain process memory, so do not automatically upload them.

**R04 — release candidate.** Produce checksummed/signed artifacts, dependency/model notices, known limitations, compatibility results and rollback instructions. Keep updates user-initiated for the pilot.

**Gate:** installable release candidate, no open critical delivery/cancellation/data-loss defects, and published test evidence for the support claims. Build/test artifacts locally; external publication is a separate release action.

### M4 — limited user pilot, 2–4 weeks

**P01 — recruit and baseline.** Target 5–10 consenting testers across both desktops. Measure task completion and correction effort against their existing workflow without requiring raw audio collection.

**P02 — observe and fix.** Track setup completion, successful dictation sessions, manual fallback frequency, edit effort, cold/warm latency and crash/recovery cases. Use opt-in reports, not background content telemetry.

**P03 — release decision.** Fix critical failures, document remaining limitations and evaluate whether integration or speech quality is the main barrier to adoption. Do not expand desktop/model scope before the primary workflow is stable.

**Gate:** repeated daily use on both priority desktops with the acceptance evidence below. Ship an offline pilot only with explicit supported configurations and known limits.

### M5 — optional cloud processing, separately estimated at 1–2 weeks

**C01 — select one provider.** Evaluate current API, supported languages, retention controls, cancellation, cost and latency. Choose based on the actual pilot needs; do not prematurely bake a vendor into the core.

**C02 — explicit opt-in mode.** Add user-supplied credentials in a desktop secret store, a local/cloud selector, a clear indication of what leaves the device, timeouts, bounded retry, authentication/rate-limit errors and a way to remove credentials. If the keyring is unavailable, offer session-only credentials rather than plaintext storage.

**C03 — failure and privacy tests.** Verify local mode remains independent of credentials/network; cloud errors cannot trigger duplicate delivery; cancellation discards late results; logs contain no credentials/audio/text. Add a mock provider for deterministic CI and an opt-in live smoke test with a usage cap.

**Gate:** cloud mode works only after explicit selection; offline mode has no provider dependency; failed uploads and uncertain billing outcomes are handled transparently. Generative rewriting and a first-party subscription backend remain separate features.

**Overall estimate:** M0–M4 total roughly 8–14 weeks to a limited offline pilot; M5 adds roughly 1–2 weeks. These are planning ranges, not promises. Integration obstacles or missing test hardware can change them.

## 6. First sprint: exact order

1. Create a minimal Cargo workspace with `apps/desktop`, `crates/core`, `crates/platform`, and `tools/flowctl`; add audio/ASR crates in M1 when their implementation begins.
2. Implement a machine-readable diagnostic report with a human-readable CLI view. Save a redacted environment manifest for each test session.
3. Bind a toggle action and cancellation without microphone access. Verify event delivery while another application is focused.
4. Implement a fixed-text clipboard/manual-copy test and then the portal-based automatic input experiment.
5. Exercise a GTK text editor, browser field and Electron editor on both desktops; add terminal review mode. Record evidence, permission prompts and failed routes.
6. Write a short architecture decision record selecting adapters and the initial minimum desktop versions. Only then start microphone capture and worker integration.

First-sprint deliverables: runnable diagnostic/activation/insertion harness, build instructions, two environment manifests, compatibility observations, and the adapter decision. The demo is successful when fixed text reaches the intended test field and every failure leaves a usable manual route.

## 7. Validation and definition of done

### Performance and quality targets

All values are proposed targets, not measured results. Record reference CPU, RAM, OS, microphone, model checksum, decoding settings and power mode alongside results.

- Recording feedback p95 ≤150 ms from receipt of activation, with permissions already granted.
- Release-to-ready text p95 ≤2 seconds for 5–15-second utterances with the chosen warm model. Report capture drain, inference tail, transformation and insertion timing separately; report cold start separately.
- At least 99% exact intended insertions in 200 attempts per certified desktop/app pair, with zero observed wrong-window or duplicate automatic attempts. Treat this as a release sample, not proof of a universal failure rate.
- At least 100 consented evaluation utterances; score raw word error rate, domain-term errors and meaning preservation separately. Initial clean-English WER goal ≤10%; noisy/accented/domain slices must be reported independently.
- No insertion after cancellation, no automatic submission key, no unbounded recording buffer, and no silent switch from local to cloud.

If accuracy and latency conflict, document the model tradeoff and revise the default or supported hardware explicitly. Do not remove slow trials from reported distributions. Before M1 ends, establish RAM, storage, idle CPU and model-load budgets from real measurements.

### Desktop/app matrix

For both selected GNOME and KDE releases, cover a native toolkit editor, Firefox or Chromium, an Electron editor, and a terminal in manual mode. Test native Wayland and XWayland separately where present. Add sandboxed application coverage before claiming support there. Expand from the feasibility smoke tests to 200 attempts per certified pair in M3.

Scenarios include: no editable focus; focus change during processing; user clipboard changes; non-ASCII text; modifier keys still held; permission grant/deny/revoke; app/core/worker restart; repeated activation; stop then cancel; USB/Bluetooth disconnect; mute/silence; suspend/resume; model missing/corrupt; disk full; loss of network during download; package upgrade.

### Automated checks

Core tests cover transition legality, stale events, cancellation races, bounds, timeout/restart and delivery attempt accounting. Audio tests use fixtures for conversion, silence and limits. Model tests use a local fixture server for interruption, checksum mismatch and atomic replacement. Text tests cover intentional replacements and preservation of raw results. Integration tests use fake adapters/workers to exercise failures without desktop access.

CI runs formatting, linting, relevant tests and the target build. Desktop certification happens in actual graphical sessions with at least one physical reference laptop. Tests unable to run are recorded as untested; mocks never certify real portal behavior.

### Each implementation task is done when

The behavior is implemented, relevant checks pass, failure paths are exercised, setup/limitations are documented, and evidence is attached to the task or repository. Avoid carrying a task as complete merely because the happy-path demo works.

## 8. Execution records and remaining decisions

Create these records as implementation produces evidence:

- `docs/decisions/`: process boundaries, adapter choice, model selection and packaging baseline.
- `docs/compatibility.md`: exact tested versions, app/session type, outcome and limitations.
- `docs/benchmarks/`: fixture manifest, method, hardware and measured distributions.
- `docs/release-checklist.md`: reproducible build, install/upgrade checks and supported configurations.

The next work can begin without further product clarification. Remaining decisions have explicit deadlines: desktop minimum versions at M0 exit; default model and hardware/resource floor at M1 exit; final alpha support list at M3 exit; first cloud vendor and budget before M5. Additional languages and persistent history require their own scope and validation decisions.

**Immediate build target: M0, starting with `flowctl doctor` and the fixed-text insertion harness.**
