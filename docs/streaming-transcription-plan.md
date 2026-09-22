# Plan: transcribe while recording

Goal: cut the delay between releasing the hotkey and the paste landing. Today the
whole clip is transcribed after release. With this change, speech is transcribed
in the background during the recording, and on release only the last pause-to-end
tail is left to process.

Status: implemented (September 2026). Deviations from the original plan are
noted inline under "As built".

## Design in one paragraph

Keep `parec` writing raw PCM to the protected file exactly as today. A new
segmenter thread in the desktop app tails that file, runs voice activity
detection (VAD) on the incoming samples, and every time it sees a pause of
roughly 600 ms after at least 1 s of speech it "commits" the audio up to that
pause as a chunk. Each chunk is sent to the worker immediately with a byte range
into the same file; the worker transcribes it while the user keeps talking. On
release, the app sends one final chunk for the tail, waits for all chunk results
in order, joins them, and continues with the existing clean-up and delivery path.
Nothing changes for the user except that the processing spinner is shorter.

## Why this shape

- **Commit at pauses, not on a fixed timer.** Fixed windows cut words in half and
  force the whisper.cpp "stream" style of re-transcribing overlapping windows,
  which wastes compute and produces flicker. Cutting at silence gives Whisper
  complete phrases and means every chunk is transcribed exactly once.
- **Byte ranges, not a second copy of the audio.** The recorder already owns a
  0600 file in `$XDG_RUNTIME_DIR`. Passing `offset`/`length` keeps the "audio
  never leaves the runtime dir" property and needs no new IPC channel.
- **Ordered join in the app, not in the worker.** The worker stays stateless per
  request. The app already owns the session id and knows when the user released,
  so it is the right place to assemble.
- **Fallback is free.** If VAD is unavailable or the worker is busy, the app sends
  the whole clip as one chunk, which is exactly today's behaviour.

## As built

- The segmenter uses an adaptive energy detector with hysteresis to find cut
  points, not Silero. Linking ggml into the desktop app just for chunking was
  not worth it: the worker runs the neural Silero VAD on every chunk anyway,
  so cut-point quality only needs to be "somewhere in a real pause".
- whisper.cpp applies its built-in VAD only in `whisper_full`, and `whisper-rs`
  calls the per-state entry point, so the worker runs `WhisperVadContext`
  explicitly and trims the clip to the speech envelope (with 150 ms padding)
  rather than concatenating speech segments. Internal pauses survive, which
  keeps paragraph detection working; a clip with no speech returns empty text.
- After at least one committed chunk, a silent tail is not sent to the worker.
  The first chunk of a session is always sent so quiet speech that the energy
  detector missed still reaches the neural VAD.
- Paragraph joining lives in `mumbl_core::join_pieces` and is shared by the
  worker (between Whisper segments) and the app (between chunks).
- Worker thread count follows `available_parallelism` clamped to 2..=8.

## Protocol change (mumbl-asr)

`WorkerRequest` gains optional fields; missing fields mean "whole file", so old
and new binaries interoperate during rollout.

```rust
pub struct WorkerRequest {
    pub id: u64,                 // session id, unchanged
    pub audio_path: PathBuf,
    pub language: Option<String>,
    pub chunk: Option<u32>,      // 0-based index within the session
    pub byte_offset: Option<u64>,// into audio_path, must be even
    pub byte_length: Option<u64>,
    pub initial_prompt: Option<String>, // committed text so far, for continuity
}
pub struct WorkerResponse {
    pub id: u64,
    pub chunk: Option<u32>,      // echoed back
    pub ok: bool,
    pub text: String,
    pub error: Option<String>,
}
```

Worker changes in `workers/whisper/src/main.rs`:

- Read only the requested byte range.
- If `initial_prompt` is present, pass it via `set_initial_prompt` and keep
  `set_no_context(true)`. The prompt gives Whisper casing and punctuation
  context across chunk boundaries without letting decoder tokens leak.
- Everything else, including the persistent state and the failure reset, stays.

The worker stays strictly request-then-response over stdin/stdout. The app never
has more than one request in flight per worker, which sidesteps interleaving.

## Segmenter (new, in mumbl-audio)

`Recorder` grows a `Segmenter` companion running on its own thread:

1. Poll the raw file every 100 ms, read new bytes past the last seen position.
   This replaces the per-frame file read that `level()` does today; the
   segmenter publishes the peak level too, so the overlay reads a shared atomic
   instead of the disk.
2. Feed the new samples to VAD. Preferred: whisper.cpp's Silero VAD through
   `whisper_rs::WhisperVadContext`, which needs the small `ggml-silero-v5.1.2`
   model added to `mumbl-asr::install_model` alongside the Whisper models.
   Fallback if the VAD model is not installed: an energy threshold with
   hysteresis, which is worse on noisy microphones but keeps the feature working.
3. When silence of at least 600 ms follows at least 1 s of accumulated speech,
   emit a `Chunk { index, byte_offset, byte_length }` on a channel. Also emit a
   chunk when unsent speech exceeds 15 s regardless of pauses, so a monologue
   still gets committed.
4. On `stop()`, emit the final tail chunk covering everything after the last
   commit, then close the channel. If the total captured audio is under 100 ms,
   emit nothing so the existing `RecordingTooShort` path fires.

Important detail: the commit point is placed in the middle of the silence, not at
its start, and each chunk includes 200 ms of padding on both sides. Whisper
transcribes noticeably worse when a clip starts on the first phoneme.

## Session pipeline (desktop app)

`Shared::stop_recording` today spawns one thread that does stop → transcribe →
deliver. It becomes:

- **On start:** spawn a `ChunkPump` thread for the session. It owns the worker
  lock for the duration of the session, receives `Chunk`s from the segmenter,
  sends each to the worker with the accumulated committed text as
  `initial_prompt`, and appends results to `Vec<Option<String>>` indexed by
  chunk. It stops when the channel closes and the last response arrives.
- **On stop:** stop `parec`, tell the segmenter to flush the tail, then join the
  pump. The joined text goes through the same `machine.finish` → clean →
  deliver code as today. Phase transitions stay `Recording → Finalizing →
  Transcribing → Transforming → Ready`, so the state machine and overlay are
  untouched. `Finalizing` now covers "waiting for the tail chunk".
- **On cancel or a stale id:** the pump drops all results, mirroring the
  existing "late results are ignored" rule.

Errors: a failed chunk fails the session exactly like today, through
`is_soft_failure` for empty output on the tail only. An empty committed chunk in
the middle is simply skipped, since VAD can occasionally commit a breath.

Text joining reuses the paragraph rule from the worker: a paragraph break needs
a gap of at least 2.5 s *and* sentence-final punctuation before it; anything
else is a single space. (Originally 1 s on the gap alone, which turned ordinary
thinking pauses into paragraph breaks once chunks were committed at pauses.) The worker
currently applies that rule between Whisper segments; lift it into `mumbl-core`
so both paths share it and it is unit-testable.

## Settings and controls

- `UserConfig.streaming: bool`, default on once the VAD model is present, off
  otherwise. Exposed as a checkbox in the settings window with a one-line
  explanation.
- `mumblctl install-model silero-vad` to fetch the VAD model, with the same
  SHA-256 verification as the Whisper models.
- `mumblctl doctor` reports whether streaming is active and which VAD is in use.

## Phases

1. **Protocol and worker** (small). Add the optional fields, byte-range read and
   `initial_prompt`. Ship with the app still sending whole-file requests. Zero
   behaviour change, verifiable by the existing manual test.
2. **Segmenter with energy VAD and level publishing** (medium). Land the thread,
   replace `Recorder::level`'s disk read with the shared atomic, keep chunks
   disabled behind the setting. Verifies the tailing logic without changing
   results.
3. **Chunk pump and ordered join** (medium). Turn the setting on. Compare output
   text against the whole-clip path on a fixed set of recordings; differences
   should be limited to punctuation at chunk seams.
4. **Silero VAD** (small once 1 to 3 are in). Add model download, prefer it over
   energy VAD when present.
5. **Tuning** (ongoing). Silence threshold, padding, max chunk length. Measure
   release-to-paste latency with `mumblctl` and a fixed clip before and after.

Phases 1 and 2 can be built and merged independently of each other.

## Risks and mitigations

- **Seam errors.** A word split across chunks is the main quality risk. Padding
  plus committing only at real pauses makes this rare; `initial_prompt` fixes
  most casing and punctuation drift. Keep the whole-clip path as the fallback
  setting and compare on real dictations before making streaming the default.
- **Worker contention.** Chunk transcription and the tail are serialised on one
  worker, so a slow CPU box could still have a backlog on release. The pump
  reports `chunks pending` so the overlay can stay in `Finalizing` honestly. On
  the GPU this is a non-issue.
- **Hallucination on silence-only chunks.** Mitigated by requiring 1 s of speech
  before a commit and by skipping empty middle chunks. The Silero VAD is much
  better than the energy fallback here.
- **File tailing races.** `parec` appends atomically per write; reading up to the
  current length and remembering the position is safe. Always read an even
  number of bytes and carry the odd trailing byte if any.

## Acceptance

- Release-to-paste latency on a 10 s dictation drops to roughly the cost of
  transcribing the final phrase, measured on both CPU and GPU workers.
- Text output matches the whole-clip path on a fixed corpus apart from seam
  punctuation.
- Short tap, cancel, and worker crash mid-session all return the overlay to idle
  with no stuck state, same as today.
- Old worker binaries still work with a new app and vice versa.
