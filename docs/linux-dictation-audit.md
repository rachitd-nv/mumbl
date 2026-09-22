# Linux native dictation: feasibility and architecture audit

Research date: 21 September 2026. Status: pre-implementation research and proposed design.

Follow-on: the [implementation plan](build-plan.md) defines the current build sequence, concrete acceptance gates and refined packaging/process decisions.

## Decision

**Proceed with a tightly scoped feasibility prototype.** A Linux application with the core Wispr Flow experience is feasible. The highest uncertainty is reliable desktop integration: invoking recording globally and delivering the correct text to the correct application. Speech recognition is an available component; a dependable Linux dictation workflow is the product to build.

Wispr explicitly lists Linux as unsupported. However, Linux dictation already exists: Handy and Speech Note are credible baselines. The opportunity is better installation, predictable Wayland behavior, low latency, and faithful text cleanup—not simply providing speech recognition on Linux. [Wispr system requirements](https://docs.wisprflow.ai/articles/1036674442-Supported-devices-and-system-requirements), [Handy](https://github.com/cjpais/Handy), [Speech Note](https://github.com/mkiol/dsnote).

This is a documentation-based feasibility audit, not a source-code security audit or measured performance study. The workspace contained no implementation. No desktop compatibility, model accuracy, latency, or commercial demand has been experimentally established here. API documentation describes capabilities; it does not prove their availability in every installed desktop version.

## 1. Problem statement

**For Linux users who write messages, documents, and developer prompts throughout the day, provide an explicitly activated voice input tool that converts speech into editable text and delivers it to a supported application with minimal interruption, while making privacy and failure behavior predictable.**

The proposed interaction is: invoke shortcut → see/hear recording confirmation → speak → stop → transcribe → optionally clean up → deliver once → recover easily if delivery fails.

Break the problem into six independently testable responsibilities:

1. **Activation:** global hold-to-talk or toggle, cancellation, no shortcut conflicts, clear microphone state.
2. **Capture:** select the intended microphone, survive device changes, avoid clipping words, bound recording duration.
3. **Recognition:** handle accents, punctuation, names, terminology, silence, and the chosen languages on realistic hardware.
4. **Transformation:** distinguish faithful dictation from optional rewriting; preserve facts, numbers, paths, and identifiers.
5. **Delivery:** maintain focus, insert Unicode correctly, handle GUI and terminal paste conventions, prevent duplicate delivery.
6. **Operations:** install without fragile manual setup, explain missing permissions, manage models, diagnose failures without collecting speech.

**Confirmed requirements:** prioritize Ubuntu/GNOME and KDE; offline first after model download, with optional explicit cloud processing.

**Remaining planning assumptions:** x86-64 first; English is the initial evaluation language, not a claim that multilingual models only support English. Exact distribution releases and desktop versions, hardware floor, team skills, languages, and commercial model remain decisions to validate with the user.

**MVP:** toggle recording everywhere supported; hold-to-talk where press/release events work; microphone picker and level meter; one local model family; raw/clean text modes; model download and verification; explicit copy/manual-paste fallback; cancel; replay the last result from memory; setup diagnostics. Offer an ordinary launcher/settings window even where tray integration is unavailable.

**Later:** per-app style profiles, richer vocabulary tools, additional engines, multilingual evaluation, local generative rewriting, IBus/Fcitx integration, and cloud providers. Exclude meeting recording, diarization, screen understanding, autonomous commands, and universal app support from the first release.

## 2. Existing solutions and build-versus-reuse

**Handy:** an MIT-licensed offline dictation application with Rust/Tauri code, local models, VAD, and shortcut-driven delivery. Its own Linux notes document Wayland input-tool dependencies, desktop-configured shortcuts, and an overlay that can steal focus. Use it as the primary practical baseline and evaluate contributing or forking if a webview UI is acceptable. Do not assume its Linux integration is already solved. [Handy repository and Linux notes](https://github.com/cjpais/Handy).

**Speech Note:** an established Linux offline speech application supporting transcription, speech synthesis, and translation. Its dependency list includes Qt and multiple recognition engines. Use it as a reference for model distribution and audio workflows; measure whether its interaction model meets the intended rapid dictation experience. [Speech Note repository](https://github.com/mkiol/dsnote).

**Unofficial Wispr port:** a community project says it repackages proprietary Wispr binaries. It is not official Linux support or a suitable foundation for an independently owned product. Do not reuse proprietary binaries or service interfaces as the architecture. [Community installation documentation](https://github.com/wispr-flow-linux/wispr-flow-linux/blob/main/docs/installation.md).

**Recommendation:** benchmark existing tools during the feasibility phase. Build a new application only if the desired native UI, privacy behavior, and measured integration improvements justify ownership of another desktop client. Reuse maintained inference engines rather than training a speech model. Review exact source and model licenses before distributing any reused assets.

## 3. Linux integration findings

### Global shortcuts: high priority

The GlobalShortcuts portal defines session-based binding and activation/deactivation events, which make it a candidate for both toggle and hold-to-talk. Availability and behavior must be probed on the installed backend. The fallback is a desktop-configured shortcut invoking `flowctl toggle`; this does not inherently provide key-release events. Promise toggle first where hold-to-talk cannot be verified. [GlobalShortcuts API](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.GlobalShortcuts.html).

### Text insertion on Wayland: critical feasibility gate

Prototype consented RemoteDesktop keyboard control with libei/EIS. That portal supports device selection, user permission, and session restoration options. It provides input events, not guaranteed text insertion into an editable field. Request keyboard access only; screen capture is not needed for this design. Treat persistence as a capability to test, not a promise of one-time consent. [RemoteDesktop API](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html).

Clipboard access is a separate concern. The Clipboard portal extends compatible sessions; it is not an unrestricted, standalone clipboard API. Prototype clipboard ownership plus a paste shortcut only when the necessary capabilities are granted. If unavailable, present the transcript in a focused UI with an explicit copy action and manual paste. [Clipboard API](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Clipboard.html).

Compositor-specific virtual-keyboard adapters may help on compatible desktops. `wtype` demonstrates Unicode and key-event injection, but must not be treated as a universal Wayland API. Keep these adapters optional and capability-tested. X11 gets a separate clipboard/XTest adapter; successful X11 or XWayland tests do not certify native Wayland applications. [wtype](https://github.com/atx/wtype), [Wayland architecture FAQ](https://wayland.freedesktop.org/faq.html).

Do not make a privileged virtual-input daemon or broad input-device permissions the default onboarding path. If a narrowly scoped helper becomes necessary, it is a separate design decision with an explicit permission boundary. An input-method integration is worth investigating later, but adds setup and toolkit coverage work.

### Focus and application context: critical correctness risk

Our design must not assume it can inspect arbitrary focused fields or restore another application's focus on every desktop. Use non-focusing recording indicators only after testing them. Where target identity can be observed, revalidate before delivery; where it cannot, offer explicit delivery confirmation/manual paste rather than claim wrong-window prevention. Default unfamiliar environments to manual delivery. Automatic delivery in certified environments still has a residual focus race.

Never synthesize Enter to submit a message or execute a command. Terminal mode should default to preview/manual paste, preserve literal text, and avoid automatic trailing newlines; pasted multiline content itself can be hazardous. Password-field detection is best effort where metadata exists, not a universal guarantee.

### Compatibility claims must be narrow

Initial lab targets: Ubuntu 24.04 and 26.04 with their shipped GNOME Wayland sessions; one explicitly recorded KDE Plasma Wayland installation; one available X11 session. Stretch targets: Sway and Hyprland. These are proposed test targets, not certified configurations. Record actual compositor, portal backend, and package versions for every result.

For each, distinguish: shortcut works; hold release works; recording works; clipboard access works; simulated paste works; target receives the exact text; cancellation works. Cover native Wayland GTK/Qt apps, Firefox/Chromium, an Electron editor, XWayland apps, a terminal, and sandboxed applications separately.

## 4. Recommended technology stack

**Desktop shell: Rust + GTK4 through gtk-rs, with libadwaita if GNOME styling is desired.** This is the preferred interpretation of “native”: native widgets and no embedded web UI. GTK integration and UI work require relevant skills; KDE users should test its appearance and conventions. GTK bindings are documented and maintained. [gtk-rs](https://gtk-rs.org/gtk4-rs/git/book/).

**Alternative: Tauri 2 + React/TypeScript + Rust.** Choose this if web UI expertise and potential cross-platform reuse matter more than native widgets. Tauri uses WebKitGTK on Linux and has Linux system dependencies; it does not eliminate platform integration work. **Qt 6/C++** is another reasonable native option for a Qt-experienced team, especially with a KDE emphasis. Avoid selecting a UI toolkit before the integration prototype proves the hard path. [Tauri webview architecture](https://v2.tauri.app/reference/webview-versions/), [Linux prerequisites](https://v2.tauri.app/start/prerequisites/), [Speech Note’s Qt usage](https://github.com/mkiol/dsnote).

**Session core: Rust.** Own the recording state machine, capability registry, cancellation, provider selection, and delivery ledger. Use session D-Bus for shell/CLI control and desktop portals. Keep inference outside the UI thread and in a restartable child worker. Use a permission-restricted Unix socket or inherited pipes for worker IPC; no public HTTP listener is needed.

**Audio: GStreamer capture and conversion, initially `pulsesrc`.** This accesses PulseAudio and PipeWire's PulseAudio-compatible service; probe available devices and explicitly exclude monitor sources by default. Convert captured audio to the selected model's required sample format. Direct PipeWire integration can follow if a measured requirement warrants the added work. [GStreamer pulsesrc](https://gstreamer.freedesktop.org/documentation/pulseaudio/pulsesrc.html), [PipeWire PulseAudio server](https://docs.pipewire.org/page_man_pipewire-pulse_1.html).

**Local recognition: whisper.cpp worker.** Start with a small/base model candidate on CPU; optionally offer a larger model after benchmarking. GPU support is an optional accelerator, not a baseline installation requirement. whisper.cpp documents CPU and several GPU paths, including Vulkan. A model/runtime supporting batch transcription does not automatically provide stable streaming results. [whisper.cpp](https://github.com/ggml-org/whisper.cpp).

**Evaluation alternatives:** faster-whisper is useful for a Python benchmark harness or NVIDIA-focused deployments; sherpa-onnx is a candidate if streaming or a different model family materially improves measured latency. Keep one production engine initially. Compare on identical audio, language, decoding settings, and hardware; upstream throughput numbers are not our user-perceived latency. [faster-whisper](https://github.com/SYSTRAN/faster-whisper), [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx).

**Cleanup:** deterministic whitespace and explicit replacement rules first. Preserve the raw transcript. Optional LLM cleanup should be a separate provider with a timeout and raw-text fallback, enabled by the user. Preserve negation, numbers, entities, code and intent; offer preview for substantial rewrites. Do not make generic rewriting necessary for dictation to function.

**Storage:** a small configuration file for preferences; model cache with manifests and checksums; SQLite only if persistent history/vocabulary needs it. Audio is memory-only by default, with bounded buffers. History is opt-in. Use the desktop secret store for any future provider keys. A database file alone is not encrypted storage.

**Distribution:** first package for the chosen Ubuntu test target, then RPM for a validated second target. AppImage may be useful for trials but does not remove system integration dependencies. Evaluate Flatpak after the portal path works end-to-end in a sandbox. Choose a supported library baseline, sign release artifacts, verify models, and test clean install, upgrades, rollback and uninstall. These are design recommendations, not packaging work completed in this audit.

## 5. Proposed architecture

```mermaid
flowchart TD
    U[GTK settings and recording status] <-->|Session D-Bus| C[Rust session core]
    H[Portal shortcut or flowctl] --> C
    A[Microphone through GStreamer] --> B[Bounded PCM buffer and VAD]
    C --> A
    B --> W[Restartable local ASR worker]
    W --> R[Raw transcript]
    R --> P[Optional cleanup provider]
    R --> D[Delivery controller]
    P --> D
    C --> D
    D --> X[Desktop capability adapter]
    X --> T[Supported target application]
    D --> F[Review and manual copy fallback]
    C <--> S[Preferences and model manifest]
    B -. Explicit cloud mode only .-> N[Optional remote ASR provider]
    N -.-> R
```

**Process boundaries:** a per-user core owns capture and delivery; a GTK process presents controls; a local worker loads the model and can crash/restart independently. A single implementation may initially combine shell and core if their module boundaries are preserved, but inference remains isolated. No account server, container orchestration, or hosted database is required for the local MVP.

**State machine:** Idle → Recording → Finalizing → Transcribing → OptionalCleanup → Ready → DeliveryAttempted → Idle. Error and Cancelled are terminal states for a session. A session identifier flows through every message; cancellation discards late results. Permit at most one active recording initially. Bound queues, worker timeouts, audio duration, and model memory use.

**Contracts:** `AudioCapture`, `AsrProvider`, `TextTransform`, `ShortcutBackend`, and `TextDeliveryBackend`. Capabilities include press/release events, clipboard sharing, simulated keys, target identity, and delivery acknowledgement. Keep user-selected policies separate from platform capabilities. An adapter can report `attempted`, `confirmed` only where acknowledgement exists, or `manual_required`.

**Delivery discipline:** prevent duplicate attempts within the running session, but do not claim transactional exactly-once delivery into arbitrary third-party apps. If a crash leaves outcome uncertain, show the saved result for user-controlled retry; never automatically replay it. Wait for clipboard transfer where observable, retain ownership long enough for the target to read, and restore previous content only when ownership has not changed. Do not overwrite a clipboard copied by the user during transcription.

**Future cloud boundary:** provider keys and network calls belong in the core/provider layer. No silent local-to-cloud fallback. A user-supplied-key model can avoid a first-party service; a subscription product requires its own authenticated gateway, quotas, billing and abuse controls. Never ship a shared provider secret in the desktop binary. Select providers only after language, latency, retention, and budget requirements are known.

Suggested repository boundaries:

```text
apps/desktop/             GTK application
crates/core/              state machine and policies
crates/audio/             capture, resampling, buffering
crates/platform/          portal, X11 and optional compositor adapters
crates/asr/               provider contract and worker client
crates/text/              cleanup and vocabulary rules
crates/storage/           preferences, models, optional history
workers/whisper/          pinned whisper.cpp integration
tools/flowctl/            toggle, stop, cancel, diagnostics
tests/fixtures/           consented audio and expected text
tests/desktop/            reproducible manual/automated scenarios
packaging/               distro packaging
docs/                    decisions and compatibility evidence
```

## 6. Risk register and release evidence

- **Critical — delivery fails or reaches the wrong window.** Prototype the permission and insertion path first. Gate support on real application tests; manual fallback when target safety is uncertain.
- **High — permission UX is too disruptive.** Test first launch, denial, revocation, restart, logout and reboot. Record whether consent persists on each supported installation.
- **High — unacceptable CPU latency or memory pressure.** Benchmark before picking the default model; offer a smaller model and report cold-start separately.
- **High — cleanup changes meaning.** Preserve raw output; test numbers, negation, names and commands; disable aggressive rewriting by default.
- **High — microphone capture fails silently.** Test Bluetooth, USB disconnect, default-device changes, mute, busy devices, suspend/resume and no-speech input.
- **Medium — packaging and GPU drivers create support debt.** Certify a narrow CPU baseline first and optional accelerators separately.
- **Medium — privacy expectations exceed implementation.** No speech/text logs by default; opt-in history and cloud; test outbound traffic in offline mode and inspect crash reports. Clarify that explicit copying can expose text to the user's clipboard manager.
- **Medium — no compelling improvement over existing apps.** Evaluate Handy and Speech Note with the same workflow tests before committing to a full rebuild.

**Proposed acceptance targets, not measurements:** recording feedback p95 ≤150 ms after a received activation event; release-to-ready text p95 ≤2 seconds for 5–15-second utterances on declared reference hardware with the model warm; ≥99% successful intended insertions over at least 200 scripted/manual attempts per certified desktop/app combination; zero observed wrong-target deliveries or duplicate automatic attempts. Measure end-to-end latency as final audio drain + recognition tail + cleanup + delivery, with stage timings. Cold startup gets a separate reported distribution.

For speech quality, create a consented corpus of at least 100 utterances across clean/noisy audio, accents, names, punctuation, and developer vocabulary. Measure word error rate on raw recognition, entity/number preservation, and human-rated edit effort on cleaned text. Do not compare cleaned prose to verbatim references as though it were raw recognition. Use an initial clean-English WER goal ≤10% as a planning target, then revise it against the actual audience. Also record peak RAM, model disk size, idle CPU, and power use; set budgets after choosing reference hardware.

Headless CI can test state transitions, cancellation, buffer bounds, provider errors and text transforms. It cannot certify compositor permissions, focus, physical keyboard behavior or microphone routing. Use actual graphical sessions and at least one representative laptop; VMs supplement rather than replace those checks.

## 7. Delivery plan and decision gates

The following are rough engineering estimates for one developer experienced in Rust/Linux, not commitments. Limited toolkit experience, difficult desktop versions, or broad language support could substantially extend them.

1. **Feasibility, 1–2 weeks:** compare baselines; probe portal versions; implement shortcut → fixed Unicode text delivery on GNOME/KDE; add microphone capture; test focus and reboot behavior. **Gate:** a usable automatic path exists for at least one target without broad privileged setup, with an understandable fallback elsewhere. If not, narrow scope or reassess an input-method approach before building a full UI.
2. **Vertical slice, 2–3 weeks:** local worker, model installation, end-to-end toggle dictation, cancellation, copy fallback, minimal GTK UI. **Gate:** target-hardware latency and faithful text are acceptable.
3. **MVP hardening, 3–5 weeks:** capability-based onboarding, second desktop, packaging, vocabulary rules, recovery, microphone tests, diagnostics. **Gate:** published compatibility evidence and repeatable clean installations.
4. **Pilot, 2–4 weeks:** real users across declared machines/apps, measure edit effort and completion rates, fix friction, assess whether optional cleanup is worth its latency. **Gate:** users prefer the workflow over the baseline tools and keyboard-only writing for relevant tasks.

Total planning range: roughly 8–14 weeks to a limited supported pilot, not universal Linux compatibility or full Wispr feature parity. Local mode has no per-minute provider bill, but development, distribution, device testing, and maintenance remain costs. If cloud is added, budget monthly audio minutes × provider rate, plus rewrite tokens, backend and support; this audit does not invent a price before a provider is selected.

**Next recommended action:** implement the integration feasibility harness, beginning with fixed-text delivery rather than AI. That experiment will resolve the architecture's largest uncertainty and tell us whether a clean native product is practical on the desktops we intend to support.
