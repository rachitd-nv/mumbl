use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const SAMPLE_RATE: u32 = 16_000;
pub const CHANNELS: u16 = 1;
/// Bytes per millisecond of 16 kHz mono s16le audio.
pub const BYTES_PER_MS: u64 = 32;

/// A committed span of the capture file that is ready to be transcribed.
///
/// Chunks are emitted in order and never overlap. `speech_start_ms` and
/// `speech_end_ms` bound the detected speech inside the chunk (relative to the
/// start of the recording) so the caller can decide paragraph breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub index: u32,
    pub byte_offset: u64,
    pub byte_length: u64,
    pub speech_start_ms: i64,
    pub speech_end_ms: i64,
}

impl Chunk {
    pub fn duration_ms(&self) -> i64 {
        (self.byte_length / BYTES_PER_MS) as i64
    }
}

/// Tuning for the pause-based segmenter.
#[derive(Debug, Clone, Copy)]
pub struct SegmenterConfig {
    /// Emit chunks at pauses while recording. When false only the final chunk
    /// covering the whole capture is emitted at stop time.
    pub streaming: bool,
    /// Silence after speech that closes a chunk.
    pub pause_ms: i64,
    /// Minimum speech accumulated before a pause may close a chunk.
    pub min_speech_ms: i64,
    /// Padding kept after the last speech frame in a chunk.
    pub pad_ms: i64,
    /// Chunks are closed at the next short pause once they hold this much speech.
    pub soft_max_ms: i64,
    /// Chunks are closed unconditionally at this length.
    pub hard_max_ms: i64,
}

impl SegmenterConfig {
    pub fn streaming(streaming: bool) -> Self {
        Self {
            streaming,
            pause_ms: 600,
            min_speech_ms: 1000,
            pad_ms: 200,
            soft_max_ms: 15_000,
            hard_max_ms: 25_000,
        }
    }
}

/// Returned by [`Recorder::stop`] when the capture ended before any meaningful
/// audio arrived (for example a brief accidental press of the hotkey).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingTooShort;

impl std::fmt::Display for RecordingTooShort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("recording is too short or contains no captured audio")
    }
}

impl std::error::Error for RecordingTooShort {}

/// The raw file has no directory entry once capture starts. Linux releases
/// it on last close, including when the desktop exits without running Drop.
pub struct CaptureBuffer {
    file: fs::File,
    path: PathBuf,
}

impl CaptureBuffer {
    pub fn new_in(dir: &Path) -> Result<Self> {
        let (file, name) = tempfile::NamedTempFile::new_in(dir)
            .context("create protected recording buffer")?
            .into_parts();
        name.close().context("unlink recording buffer")?;
        // The resident Whisper worker opens this path in a separate process.
        let path = PathBuf::from(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            file.as_raw_fd()
        ));
        Ok(Self { file, path })
    }

    /// Keep this buffer alive until all readers have opened their byte ranges.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub struct Recorder {
    child: Option<Child>,
    fixture: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
    buffer: Option<Arc<CaptureBuffer>>,
    started: Instant,
    level: Arc<AtomicU32>,
    loudness: Arc<AtomicU32>,
    heard_speech: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    segmenter: Option<JoinHandle<()>>,
    chunks: Option<Receiver<Chunk>>,
}

fn spawn_capture(mut command: Command) -> std::io::Result<Child> {
    let parent = std::process::id();
    // SAFETY: the child only makes Linux system calls and constructs errors
    // from errno between fork and exec. It must not allocate or take locks.
    unsafe {
        command.pre_exec(move || {
            let signal = libc::SIGKILL as libc::c_ulong;
            let unused: libc::c_ulong = 0;
            if libc::prctl(libc::PR_SET_PDEATHSIG, signal, unused, unused, unused) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // If the parent died before prctl, the signal was never armed for it.
            if libc::getppid() as u32 != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
    command.spawn()
}

/// Names a raw s16le 16 kHz mono file that replaces the microphone, played
/// at real time and then followed by silence until the take stops.
pub const AUDIO_FIXTURE_ENV: &str = "MUMBL_AUDIO_FIXTURE";

const BYTES_PER_SECOND: usize = 32_000;

enum Capture<'a> {
    Process(&'a Path),
    Fixture(Vec<u8>),
}

/// Appends `audio` in 10 ms frames on a fixed schedule, like a live source.
fn play_fixture(mut file: fs::File, mut audio: Vec<u8>, stop: &AtomicBool) {
    const FRAME: usize = BYTES_PER_SECOND / 100;
    audio.truncate(audio.len() & !1); // Keep every later frame sample-aligned.
    let silence = [0_u8; FRAME];
    let started = Instant::now();
    let mut written = 0_usize;
    while !stop.load(Ordering::SeqCst) {
        let rest = audio.get(written..).unwrap_or_default();
        let frame = if rest.is_empty() {
            &silence[..]
        } else {
            &rest[..rest.len().min(FRAME)]
        };
        if file.write_all(frame).is_err() {
            return;
        }
        written += frame.len();
        let due = started + Duration::from_secs_f64(written as f64 / BYTES_PER_SECOND as f64);
        thread::sleep(due.saturating_duration_since(Instant::now()));
    }
}

impl Recorder {
    pub fn start(source: Option<&str>) -> Result<Self> {
        Self::start_with(source, SegmenterConfig::streaming(false))
    }

    pub fn start_with(source: Option<&str>, segmenter: SegmenterConfig) -> Result<Self> {
        let capture =
            match std::env::var_os(AUDIO_FIXTURE_ENV) {
                Some(path) => Capture::Fixture(fs::read(&path).with_context(|| {
                    format!("read {AUDIO_FIXTURE_ENV} {}", path.to_string_lossy())
                })?),
                None if !mumbl_platform::command_exists("parec") => {
                    bail!("parec is required for microphone capture")
                }
                None => Capture::Process(Path::new("parec")),
            };
        let dir = mumbl_platform::ensure_runtime_dir()?;
        Self::start_with_capture(source, segmenter, capture, &dir)
    }

    fn start_with_capture(
        source: Option<&str>,
        segmenter: SegmenterConfig,
        capture: Capture,
        dir: &Path,
    ) -> Result<Self> {
        let buffer = Arc::new(CaptureBuffer::new_in(dir)?);
        // Reopen for an independent offset so seeking never moves parec's writer.
        let reader = fs::File::open(buffer.path()).context("open recording for segmentation")?;
        let (command, fixture) = match capture {
            Capture::Process(executable) => {
                let mut command = Command::new(executable);
                command.args([
                    "--raw",
                    "--format=s16le",
                    "--rate=16000",
                    "--channels=1",
                    "--latency-msec=40",
                ]);
                if let Some(source) = source {
                    command.arg(format!("--device={source}"));
                }
                command
                    .stdout(Stdio::from(buffer.file.try_clone()?))
                    .stderr(Stdio::null());
                (Some(command), None)
            }
            Capture::Fixture(audio) => (None, Some(audio)),
        };
        let level = Arc::new(AtomicU32::new(0));
        let loudness = Arc::new(AtomicU32::new(0));
        let heard_speech = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        let mut processor = Segmenter::new(segmenter, sender, level.clone(), loudness.clone());
        processor.heard_speech = heard_speech.clone();
        let stopping = stop.clone();
        // Linux ties the death signal to the spawning *thread*. The segmenter
        // lives through stop/cancel, even when a control handler starts a take.
        let (started, startup) = mpsc::sync_channel(0);
        let segmenter = thread::Builder::new()
            .name("mumbl-segmenter".into())
            .spawn(move || {
                let child = command.map(spawn_capture).transpose();
                let running = child.is_ok();
                if started.send(child).is_ok() && running {
                    processor.run(reader, &stopping);
                }
            })
            .context("start audio segmenter")?;
        let child = startup
            .recv()
            .context("audio segmenter exited during startup")?
            .context("start microphone capture")?;
        let fixture = match fixture {
            Some(audio) => {
                let file = buffer.file.try_clone()?;
                let finished = Arc::new(AtomicBool::new(false));
                let stop = finished.clone();
                let writer = thread::Builder::new()
                    .name("mumbl-audio-fixture".into())
                    .spawn(move || play_fixture(file, audio, &stop))
                    .context("start audio fixture")?;
                Some((finished, writer))
            }
            None => None,
        };
        Ok(Self {
            child,
            fixture,
            buffer: Some(buffer),
            started: Instant::now(),
            level,
            loudness,
            heard_speech,
            stop,
            segmenter: Some(segmenter),
            chunks: Some(receiver),
        })
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Location of the raw capture while the recording is active.
    pub fn path(&self) -> Option<PathBuf> {
        self.buffer
            .as_ref()
            .map(|buffer| buffer.path().to_path_buf())
    }

    /// Pin the descriptor for outstanding worker requests, even across cancel.
    pub fn buffer(&self) -> Option<Arc<CaptureBuffer>> {
        self.buffer.clone()
    }

    /// Latest microphone peak in 0..=1, published by the segmenter thread.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }

    /// Perceptual loudness of the last 100 ms in 0..=1: RMS on a decibel scale
    /// between [`LOUDNESS_FLOOR_DB`] and [`LOUDNESS_CEILING_DB`]. Unlike the raw
    /// peak this uses the whole range for ordinary speech, so it is what the
    /// on-screen meter should draw.
    pub fn loudness(&self) -> f32 {
        f32::from_bits(self.loudness.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }

    /// Whether the energy detector has seen speech-level audio past the
    /// start-up burst. A take without it is almost certainly silence.
    pub fn heard_speech(&self) -> bool {
        self.heard_speech.load(Ordering::Relaxed)
    }

    /// The stream of committed chunks. The channel closes after the final chunk
    /// once the recorder is stopped or cancelled. Can be taken once.
    pub fn take_chunks(&mut self) -> Option<Receiver<Chunk>> {
        self.chunks.take()
    }

    fn finish_segmenter(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.segmenter.take() {
            let _ = handle.join();
        }
    }

    /// Returns parec's own exit status if it ended before we stopped it,
    /// which it does only when it could not open or keep the source.
    fn stop_capture(&mut self) -> Result<Option<std::process::ExitStatus>> {
        let mut exited_early = None;
        if let Some(child) = self.child.as_mut() {
            exited_early = child.try_wait().ok().flatten();
            let _ = child.kill();
            child.wait().context("finish microphone capture")?;
            self.child = None;
        }
        if let Some((stop, writer)) = self.fixture.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = writer.join();
        }
        Ok(exited_early)
    }

    pub fn stop(mut self) -> Result<Recording> {
        let exited_early = self.stop_capture()?;
        // The capture is complete on disk; let the segmenter flush its tail chunk.
        self.finish_segmenter();
        let buffer = self.buffer.take().context("capture buffer is missing")?;
        let bytes = buffer.file.metadata()?.len();
        if bytes < 3_200 {
            if let Some(status) = exited_early.filter(|status| !status.success()) {
                bail!(
                    "the microphone stopped recording ({status}); it may be unplugged or busy. \
                     Check the microphone in Settings → Dictation"
                )
            }
            return Err(RecordingTooShort.into());
        }
        Ok(Recording {
            buffer,
            duration: self.started.elapsed(),
            bytes,
        })
    }

    pub fn cancel(self) {
        drop(self);
    }
}

/// Tails the capture file, publishes the meter level, and commits chunks at
/// pauses using an adaptive energy detector. The worker applies a proper
/// neural VAD inside each chunk; this stage only has to find safe cut points.
/// RMS level, in dBFS, that the meter shows as silence.
pub const LOUDNESS_FLOOR_DB: f32 = -46.0;
/// RMS level, in dBFS, that fills the meter. Speech at a sensible microphone
/// gain sits around -26 dBFS RMS; shouting reaches this.
pub const LOUDNESS_CEILING_DB: f32 = -18.0;

/// Maps a linear RMS value (0..=1) onto the meter's 0..=1 decibel scale.
pub fn loudness_from_rms(rms: f32) -> f32 {
    if rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db - LOUDNESS_FLOOR_DB) / (LOUDNESS_CEILING_DB - LOUDNESS_FLOOR_DB)).clamp(0.0, 1.0)
}

struct Segmenter {
    config: SegmenterConfig,
    sender: Sender<Chunk>,
    level: Arc<AtomicU32>,
    loudness: Arc<AtomicU32>,
    /// Bytes consumed from the file so far (always even).
    position: u64,
    carry: Option<u8>,
    /// End of the last committed chunk.
    committed_end: u64,
    next_index: u32,
    noise_floor: f32,
    frames_seen: u64,
    in_speech: bool,
    chunk_speech_start: Option<u64>,
    last_speech_end: Option<u64>,
    silence_run_ms: i64,
    speech_ms: i64,
    heard_speech: Arc<AtomicBool>,
}

const FRAME_MS: i64 = 20;
const FRAME_BYTES: usize = (FRAME_MS as u64 * BYTES_PER_MS) as usize;
/// The capture stream opens with a burst: the microphone's start-up pop and
/// whatever the server had buffered arrive as real samples with peaks near
/// half scale. The on-screen meter ignores this much audio (measured in
/// captured bytes, so it does not depend on how late the audio arrives) so
/// the ribbon does not spike on every trigger. Recognition still sees it.
const METER_WARMUP_BYTES: u64 = 150 * BYTES_PER_MS;

impl Segmenter {
    fn new(
        config: SegmenterConfig,
        sender: Sender<Chunk>,
        level: Arc<AtomicU32>,
        loudness: Arc<AtomicU32>,
    ) -> Self {
        Self {
            config,
            sender,
            level,
            loudness,
            position: 0,
            carry: None,
            committed_end: 0,
            next_index: 0,
            noise_floor: 0.004,
            frames_seen: 0,
            in_speech: false,
            chunk_speech_start: None,
            last_speech_end: None,
            silence_run_ms: 0,
            speech_ms: 0,
            heard_speech: Arc::default(),
        }
    }

    fn run(mut self, mut file: fs::File, stop: &AtomicBool) {
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut pending: Vec<u8> = Vec::with_capacity(2 * FRAME_BYTES);
        loop {
            let stopping = stop.load(Ordering::SeqCst);
            // Drain everything currently in the file.
            loop {
                if file
                    .seek(SeekFrom::Start(self.position + pending.len() as u64))
                    .is_err()
                {
                    break;
                }
                let read = match file.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                let mut bytes = &buffer[..read];
                if let Some(carry) = self.carry.take() {
                    pending.push(carry);
                }
                if (pending.len() + bytes.len()) % 2 == 1 {
                    self.carry = bytes.last().copied();
                    bytes = &bytes[..bytes.len() - 1];
                }
                pending.extend_from_slice(bytes);
                self.publish_level(&pending);
                let whole_frames = pending.len() / FRAME_BYTES * FRAME_BYTES;
                for frame in pending[..whole_frames].chunks_exact(FRAME_BYTES) {
                    self.process_frame(frame);
                }
                pending.drain(..whole_frames);
                if read < buffer.len() {
                    break;
                }
            }
            if stopping {
                // Account for a trailing partial frame so the tail chunk covers
                // every captured sample.
                if !pending.is_empty() {
                    let len = pending.len() - pending.len() % 2;
                    self.position += len as u64;
                }
                self.emit_tail();
                self.level.store(0_f32.to_bits(), Ordering::Relaxed);
                self.loudness.store(0_f32.to_bits(), Ordering::Relaxed);
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn publish_level(&self, bytes: &[u8]) {
        if self.position + (bytes.len() as u64) < METER_WARMUP_BYTES {
            self.level.store(0_f32.to_bits(), Ordering::Relaxed);
            self.loudness.store(0_f32.to_bits(), Ordering::Relaxed);
            return;
        }
        let tail = &bytes[bytes.len().saturating_sub(3_200)..];
        let peak = tail
            .chunks_exact(2)
            .map(|sample| i16::from_le_bytes([sample[0], sample[1]]).unsigned_abs())
            .max()
            .unwrap_or(0);
        let level = (peak as f32 / i16::MAX as f32).clamp(0.0, 1.0);
        self.level.store(level.to_bits(), Ordering::Relaxed);
        // The meter uses the AC component only. When the audio server resumes
        // a suspended microphone, the codec wakes with a DC step that settles
        // over about a second; plain RMS reads that as full-scale sound.
        self.loudness
            .store(loudness_from_rms(rms_ac(tail)).to_bits(), Ordering::Relaxed);
    }

    fn process_frame(&mut self, frame: &[u8]) {
        let frame_start = self.position;
        self.position += frame.len() as u64;
        let rms = rms(frame);
        self.frames_seen += 1;
        // Track the noise floor: follow quiet frames quickly, rise slowly.
        if self.frames_seen <= 5 {
            self.noise_floor = if self.frames_seen == 1 {
                rms.max(0.001)
            } else {
                self.noise_floor.min(rms.max(0.001))
            };
        } else if rms < self.noise_floor {
            self.noise_floor = self.noise_floor * 0.7 + rms.max(0.0005) * 0.3;
        } else {
            self.noise_floor = (self.noise_floor * 1.005).min(0.05);
        }
        let speech_on = (self.noise_floor * 3.5).max(0.012);
        let speech_off = (self.noise_floor * 2.0).max(0.008);
        let is_speech = if self.in_speech {
            rms > speech_off
        } else {
            rms > speech_on
        };
        if is_speech {
            if frame_start >= METER_WARMUP_BYTES {
                self.heard_speech.store(true, Ordering::Relaxed);
            }
            self.in_speech = true;
            self.silence_run_ms = 0;
            self.speech_ms += FRAME_MS;
            self.chunk_speech_start.get_or_insert(frame_start);
            self.last_speech_end = Some(self.position);
        } else {
            self.in_speech = false;
            self.silence_run_ms += FRAME_MS;
        }
        if !self.config.streaming {
            return;
        }
        let chunk_ms = ((self.position - self.committed_end) / BYTES_PER_MS) as i64;
        let has_speech = self.chunk_speech_start.is_some();
        let pause_closes = has_speech
            && self.speech_ms >= self.config.min_speech_ms
            && self.silence_run_ms >= self.config.pause_ms;
        let soft_closes = has_speech
            && chunk_ms >= self.config.soft_max_ms
            && self.silence_run_ms >= FRAME_MS * 5;
        let hard_closes = chunk_ms >= self.config.hard_max_ms;
        if pause_closes || soft_closes || hard_closes {
            let pad = self.config.pad_ms as u64 * BYTES_PER_MS;
            let cut = match self.last_speech_end {
                Some(end) if !hard_closes => (end + pad).min(self.position),
                _ => self.position,
            };
            self.emit(cut);
        }
    }

    fn emit(&mut self, cut: u64) {
        let cut = cut - cut % 2;
        if cut <= self.committed_end {
            return;
        }
        let byte_offset = self.committed_end;
        let byte_length = cut - byte_offset;
        let speech_start = self.chunk_speech_start.unwrap_or(byte_offset);
        let speech_end = self
            .last_speech_end
            .unwrap_or(cut)
            .min(cut)
            .max(speech_start);
        let chunk = Chunk {
            index: self.next_index,
            byte_offset,
            byte_length,
            speech_start_ms: (speech_start / BYTES_PER_MS) as i64,
            speech_end_ms: (speech_end / BYTES_PER_MS) as i64,
        };
        self.next_index += 1;
        self.committed_end = cut;
        self.chunk_speech_start = None;
        self.last_speech_end = None;
        self.speech_ms = 0;
        self.silence_run_ms = 0;
        self.in_speech = false;
        let _ = self.sender.send(chunk);
    }

    fn emit_tail(&mut self) {
        // Skip a tail with less than 100 ms of audio: nothing to transcribe.
        if self.position - self.committed_end < 100 * BYTES_PER_MS {
            return;
        }
        // After at least one committed chunk, a tail with no detected speech is
        // just the trailing silence before release; do not spend a worker call
        // on it. The very first chunk is always emitted so the worker's neural
        // VAD, not this energy detector, has the final say on quiet speech.
        if self.config.streaming && self.committed_end > 0 && self.chunk_speech_start.is_none() {
            return;
        }
        self.emit(self.position);
    }
}

/// RMS after a first-order high-pass at [`METER_HIGHPASS_HZ`], so DC offsets
/// and the sub-audio settle of a waking microphone do not count, while voice
/// (fundamentals from about 85 Hz, most energy well above) passes.
fn rms_ac(frame: &[u8]) -> f32 {
    let mut samples = frame
        .chunks_exact(2)
        .map(|sample| i16::from_le_bytes([sample[0], sample[1]]) as f64 / 32768.0);
    let Some(first) = samples.next() else {
        return 0.0;
    };
    let alpha = (-std::f64::consts::TAU * METER_HIGHPASS_HZ / SAMPLE_RATE as f64).exp();
    // Start the filter settled on the first sample so the window's own edge
    // does not inject a step.
    let mut previous_in = first;
    let mut previous_out = 0.0_f64;
    let mut sum = 0.0_f64;
    let mut count = 1_u32;
    for value in samples {
        previous_out = alpha * (previous_out + value - previous_in);
        previous_in = value;
        sum += previous_out * previous_out;
        count += 1;
    }
    (sum / count as f64).sqrt() as f32
}

/// Cutoff of the meter's high-pass filter.
const METER_HIGHPASS_HZ: f64 = 80.0;

fn rms(frame: &[u8]) -> f32 {
    let mut sum = 0.0_f64;
    let mut count = 0_u32;
    for sample in frame.chunks_exact(2) {
        let value = i16::from_le_bytes([sample[0], sample[1]]) as f64 / 32768.0;
        sum += value * value;
        count += 1;
    }
    if count == 0 {
        0.0
    } else {
        (sum / count as f64).sqrt() as f32
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.stop_capture();
        self.finish_segmenter();
    }
}

pub struct Recording {
    pub buffer: Arc<CaptureBuffer>,
    pub duration: Duration,
    pub bytes: u64,
}

impl Recording {
    pub fn path(&self) -> &Path {
        self.buffer.path()
    }

    /// Export the exact captured PCM as a playable 16 kHz, mono, 16-bit WAV.
    /// Publish atomically, never overwrite an existing snippet, and keep raw
    /// capture ownership unchanged so recognition and Drop still work normally.
    pub fn save_wav(&self, destination: &Path) -> Result<()> {
        let mut source = fs::File::open(self.path()).context("open recorded audio")?;
        let length = source.metadata()?.len();
        if length == 0 || length % 2 != 0 || length > u32::MAX as u64 - 36 {
            bail!("recorded audio has an invalid PCM length")
        }
        let data_len = length as u32;
        let parent = destination
            .parent()
            .context("snippet directory is missing")?;
        let mut file = tempfile::NamedTempFile::new_in(parent).context("create snippet file")?;
        file.write_all(b"RIFF")?;
        file.write_all(&(36 + data_len).to_le_bytes())?;
        file.write_all(b"WAVEfmt ")?;
        file.write_all(&16_u32.to_le_bytes())?;
        file.write_all(&1_u16.to_le_bytes())?; // PCM
        file.write_all(&CHANNELS.to_le_bytes())?;
        file.write_all(&SAMPLE_RATE.to_le_bytes())?;
        file.write_all(&(SAMPLE_RATE * CHANNELS as u32 * 2).to_le_bytes())?;
        file.write_all(&(CHANNELS * 2).to_le_bytes())?;
        file.write_all(&16_u16.to_le_bytes())?;
        file.write_all(b"data")?;
        file.write_all(&data_len.to_le_bytes())?;
        let copied = std::io::copy(&mut source, &mut file)?;
        if copied != length {
            bail!("recorded audio changed during export")
        }
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist_noclobber(destination)
            .context("publish audio snippet")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn start_fake_capture(dir: &Path) -> Recorder {
        let capture = dir.join("fake-parec");
        // A stalled source must stop even if it never writes another byte.
        fs::write(
            &capture,
            "#!/bin/sh\nhead -c 6400 /dev/zero\nexec sleep 10\n",
        )
        .unwrap();
        fs::set_permissions(&capture, fs::Permissions::from_mode(0o700)).unwrap();
        Recorder::start_with_capture(
            None,
            SegmenterConfig::streaming(true),
            Capture::Process(&capture),
            dir,
        )
        .unwrap()
    }

    #[test]
    fn capture_survives_start_handler_but_dies_with_the_app() {
        const OWNER_DIR: &str = "MUMBL_TEST_CAPTURE_OWNER_DIR";
        if let Some(dir) = std::env::var_os(OWNER_DIR) {
            let dir = PathBuf::from(dir);
            // Like a mumblctl start handler, this thread returns the recorder
            // to the app and exits immediately.
            let mut recorder =
                thread::scope(|scope| scope.spawn(|| start_fake_capture(&dir)).join().unwrap());
            let raw = recorder.path().unwrap();
            let child = recorder.child.as_mut().unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while fs::metadata(&raw).unwrap().len() < 6400 {
                assert!(child.try_wait().unwrap().is_none());
                assert!(Instant::now() < deadline, "capture never started");
                thread::sleep(Duration::from_millis(10));
            }
            assert!(child.try_wait().unwrap().is_none());
            fs::write(dir.join("pid"), child.id().to_string()).unwrap();
            std::process::exit(0); // Bypass Recorder::drop, just like an abrupt exit.
        }

        let dir = tempfile::tempdir().unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::capture_survives_start_handler_but_dies_with_the_app",
                "--nocapture",
            ])
            .env(OWNER_DIR, dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let pid = fs::read_to_string(dir.path().join("pid")).unwrap();
        // An orphan can stay a zombie until reaped, but its audio fd must close.
        let stdout = PathBuf::from(format!("/proc/{pid}/fd/1"));
        let deadline = Instant::now() + Duration::from_secs(2);
        while stdout.exists() {
            assert!(Instant::now() < deadline, "capture survived the app");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            2,
            "abandoned audio file"
        );
    }

    #[test]
    fn capture_process_stop_and_cancel_clean_up_raw_audio() {
        let dir = tempfile::tempdir().unwrap();
        let mut recorder = start_fake_capture(dir.path());
        let raw = recorder.path().unwrap();
        let metadata = fs::metadata(&raw).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            metadata.nlink(),
            0,
            "audio must never have a directory entry"
        );
        let chunks = recorder.take_chunks().unwrap();
        for _ in 0..100 {
            if fs::metadata(&raw).is_ok_and(|m| m.len() == 6400) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let recording = recorder.stop().unwrap();
        assert_eq!(recording.bytes, 6400);
        assert_eq!(chunks.into_iter().count(), 1);
        let completed = Arc::downgrade(&recording.buffer);
        let recorder = start_fake_capture(dir.path());
        let pending = recorder.buffer().unwrap();
        let cancelled = Arc::downgrade(&pending);
        assert_ne!(raw, pending.path());
        recorder.cancel();
        // An outstanding worker request pins its own descriptor across cancel.
        assert!(pending.path().exists());
        drop(pending);
        assert!(cancelled.upgrade().is_none());
        // The worker opens the completed buffer from another process.
        let read = Command::new("cat").arg(&raw).output().unwrap();
        assert!(read.status.success());
        assert_eq!(read.stdout, vec![0; 6400]);
        drop(recording);
        assert!(completed.upgrade().is_none());
    }

    #[test]
    fn audio_fixture_plays_in_real_time_then_silence() {
        let dir = tempfile::tempdir().unwrap();
        let audio: Vec<u8> = (0..4_800_i16) // 300 ms
            .flat_map(|i| (((i as f32 * 0.3).sin() * 8_000.0) as i16).to_le_bytes())
            .collect();
        let recorder = Recorder::start_with_capture(
            None,
            SegmenterConfig::streaming(true),
            Capture::Fixture(audio.clone()),
            dir.path(),
        )
        .unwrap();
        assert!(recorder.child.is_none());
        thread::sleep(Duration::from_millis(100));
        let early = fs::metadata(recorder.path().unwrap()).unwrap().len();
        assert!(early < audio.len() as u64, "played {early} bytes too fast");
        thread::sleep(Duration::from_millis(400));
        let recording = recorder.stop().unwrap();
        let captured = fs::read(recording.buffer.path()).unwrap();
        assert!(captured.len() > audio.len(), "{} bytes", captured.len());
        assert_eq!(&captured[..audio.len()], &audio[..]);
        assert!(captured[audio.len()..].iter().all(|&b| b == 0));
    }

    #[test]
    fn unavailable_microphone_is_an_error_not_a_short_take() {
        let dir = tempfile::tempdir().unwrap();
        let capture = dir.path().join("fake-parec");
        // Like `parec --device=<unplugged>`: "Stream error: No such entity", exit 1.
        fs::write(&capture, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&capture, fs::Permissions::from_mode(0o700)).unwrap();
        let recorder = Recorder::start_with_capture(
            None,
            SegmenterConfig::streaming(false),
            Capture::Process(&capture),
            dir.path(),
        )
        .unwrap();
        thread::sleep(Duration::from_millis(200));
        let error = recorder.stop().err().unwrap();
        assert!(!error.is::<RecordingTooShort>());
        assert!(error.to_string().contains("microphone"), "{error}");

        // A take stopped by us before any audio is still just too short.
        let capture = dir.path().join("silent-parec");
        fs::write(&capture, "#!/bin/sh\nexec sleep 10\n").unwrap();
        fs::set_permissions(&capture, fs::Permissions::from_mode(0o700)).unwrap();
        let recorder = Recorder::start_with_capture(
            None,
            SegmenterConfig::streaming(false),
            Capture::Process(&capture),
            dir.path(),
        )
        .unwrap();
        assert!(recorder.stop().err().unwrap().is::<RecordingTooShort>());
    }

    #[test]
    fn failed_capture_start_removes_the_buffer() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-parec");
        assert!(
            Recorder::start_with_capture(
                None,
                SegmenterConfig::streaming(false),
                Capture::Process(&missing),
                dir.path()
            )
            .is_err()
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn thirty_minute_take_exports_a_valid_wav() {
        let dir = tempfile::tempdir().unwrap();
        let buffer = Arc::new(CaptureBuffer::new_in(dir.path()).unwrap());
        // 30 minutes of 16 kHz mono s16le, the recording cap; sparse on disk.
        let bytes = 1800 * SAMPLE_RATE as u64 * 2;
        fs::File::options()
            .write(true)
            .open(buffer.path())
            .unwrap()
            .set_len(bytes)
            .unwrap();
        let recording = Recording {
            buffer,
            duration: Duration::from_secs(1800),
            bytes,
        };
        let wav_path = dir.path().join("long.wav");
        recording.save_wav(&wav_path).unwrap();
        let mut header = [0_u8; 44];
        fs::File::open(&wav_path)
            .unwrap()
            .read_exact(&mut header)
            .unwrap();
        assert_eq!(
            u32::from_le_bytes(header[40..44].try_into().unwrap()) as u64,
            bytes
        );
        assert_eq!(fs::metadata(&wav_path).unwrap().len(), 44 + bytes);
    }

    #[test]
    fn wav_export_preserves_samples_and_survives_recording_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let buffer = Arc::new(CaptureBuffer::new_in(dir.path()).unwrap());
        let raw_path = buffer.path().to_owned();
        let samples = [-32768_i16, -1024, 0, 1024, 32767]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect::<Vec<_>>();
        fs::write(&raw_path, &samples).unwrap();
        let recording = Recording {
            buffer,
            duration: Duration::from_millis(1),
            bytes: samples.len() as u64,
        };
        let wav_path = dir.path().join("snippet.wav");
        recording.save_wav(&wav_path).unwrap();
        let wav = fs::read(&wav_path).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(wav[4..8].try_into().unwrap()),
            36 + samples.len() as u32
        );
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16000);
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 32000);
        assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(wav[40..44].try_into().unwrap()),
            samples.len() as u32
        );
        assert_eq!(&wav[44..], samples);
        assert!(recording.save_wav(&wav_path).is_err());
        assert_eq!(fs::read(&wav_path).unwrap(), wav);
        assert_eq!(
            fs::metadata(&wav_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(recording);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(wav_path.exists());
    }

    #[test]
    fn failed_export_leaves_no_partial_snippet() {
        let dir = tempfile::tempdir().unwrap();
        let buffer = Arc::new(CaptureBuffer::new_in(dir.path()).unwrap());
        fs::write(buffer.path(), [1, 2, 3]).unwrap();
        let recording = Recording {
            buffer,
            duration: Duration::from_millis(1),
            bytes: 3,
        };
        let destination = dir.path().join("snippet.wav");
        assert!(recording.save_wav(&destination).is_err());
        assert!(!destination.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    fn tone(ms: i64, amplitude: f32) -> Vec<u8> {
        let samples = (ms as u64 * BYTES_PER_MS / 2) as usize;
        (0..samples)
            .flat_map(|i| {
                let value = ((i as f32 * 0.3).sin() * amplitude * i16::MAX as f32) as i16;
                value.to_le_bytes()
            })
            .collect()
    }

    fn run_segmenter(audio: &[u8], streaming: bool) -> Vec<Chunk> {
        let (sender, receiver) = mpsc::channel();
        let mut segmenter = Segmenter::new(
            SegmenterConfig::streaming(streaming),
            sender,
            Arc::new(AtomicU32::new(0)),
            Arc::new(AtomicU32::new(0)),
        );
        for frame in audio.chunks_exact(FRAME_BYTES) {
            segmenter.process_frame(frame);
        }
        segmenter.emit_tail();
        drop(segmenter);
        receiver.iter().collect()
    }

    #[test]
    fn heard_speech_ignores_silence_and_the_start_up_burst() {
        let heard = |audio: Vec<u8>| {
            let mut segmenter = Segmenter::new(
                SegmenterConfig::streaming(true),
                mpsc::channel().0,
                Arc::default(),
                Arc::default(),
            );
            for frame in audio.chunks_exact(FRAME_BYTES) {
                segmenter.process_frame(frame);
            }
            segmenter.heard_speech.load(Ordering::Relaxed)
        };
        assert!(!heard(tone(2000, 0.0)));
        assert!(!heard([tone(100, 0.5), tone(1900, 0.0)].concat()));
        assert!(heard([tone(300, 0.0), tone(500, 0.4)].concat()));
    }

    #[test]
    fn pauses_commit_chunks_in_order_without_gaps() {
        let mut audio = Vec::new();
        audio.extend(tone(300, 0.0)); // lead-in silence
        audio.extend(tone(1500, 0.4)); // phrase one
        audio.extend(tone(900, 0.0)); // pause
        audio.extend(tone(1200, 0.4)); // phrase two
        audio.extend(tone(200, 0.0));
        let chunks = run_segmenter(&audio, true);
        assert_eq!(chunks.len(), 2, "{chunks:?}");
        assert_eq!(chunks[0].byte_offset, 0);
        assert_eq!(
            chunks[0].byte_offset + chunks[0].byte_length,
            chunks[1].byte_offset
        );
        assert_eq!(
            chunks[1].byte_offset + chunks[1].byte_length,
            audio.len() as u64
        );
        // Chunk one ends 200 ms after speech stopped, i.e. inside the pause.
        assert_eq!(chunks[0].speech_end_ms + 200, chunks[0].duration_ms());
        assert!(chunks[0].speech_start_ms >= 280 && chunks[0].speech_start_ms <= 320);
        assert!(chunks[1].speech_start_ms > chunks[0].speech_end_ms + 600);
    }

    #[test]
    fn non_streaming_emits_one_tail_chunk() {
        let mut audio = tone(1500, 0.4);
        audio.extend(tone(900, 0.0));
        audio.extend(tone(1200, 0.4));
        let chunks = run_segmenter(&audio, false);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].byte_length, audio.len() as u64);
    }

    /// Runs the segmenter over a real s16le/16 kHz capture named by
    /// `MUMBL_SEGMENTER_FIXTURE` and prints the chunks. Useful when tuning.
    #[test]
    #[ignore]
    fn fixture_chunks() {
        let path = std::env::var("MUMBL_SEGMENTER_FIXTURE").expect("set MUMBL_SEGMENTER_FIXTURE");
        let audio = fs::read(path).unwrap();
        let chunks = run_segmenter(&audio, true);
        for chunk in &chunks {
            eprintln!(
                "chunk {} bytes {}..{} ({} ms) speech {}..{} ms",
                chunk.index,
                chunk.byte_offset,
                chunk.byte_offset + chunk.byte_length,
                chunk.duration_ms(),
                chunk.speech_start_ms,
                chunk.speech_end_ms
            );
        }
        assert!(!chunks.is_empty());
    }

    /// Plays the s16le/16 kHz file named by `MUMBL_AUDIO_FIXTURE` through the
    /// public start path, the way the app records, and prints the chunks.
    #[test]
    #[ignore]
    fn audio_fixture_env_replaces_the_microphone() {
        let path = std::env::var(AUDIO_FIXTURE_ENV).expect("set MUMBL_AUDIO_FIXTURE");
        let seconds = fs::metadata(path).unwrap().len() as f64 / BYTES_PER_SECOND as f64;
        let mut recorder = Recorder::start_with(None, SegmenterConfig::streaming(true)).unwrap();
        let chunks = recorder.take_chunks().unwrap();
        thread::sleep(Duration::from_secs_f64(seconds + 1.0));
        assert!(recorder.heard_speech());
        recorder.stop().unwrap();
        let chunks: Vec<_> = chunks.iter().collect();
        for chunk in &chunks {
            eprintln!("chunk {} ({} ms)", chunk.index, chunk.duration_ms());
        }
        assert!(!chunks.is_empty());
    }

    #[test]
    fn meter_rms_ignores_dc_offset() {
        let dc: Vec<u8> = std::iter::repeat_n(12_000_i16.to_le_bytes(), 800)
            .flatten()
            .collect();
        assert!(rms(&dc) > 0.3);
        assert!(rms_ac(&dc) < 1e-6);
        let tone: Vec<u8> = (0..800)
            .flat_map(|i| (((i as f32 * 0.3).sin() * 8_000.0) as i16).to_le_bytes())
            .collect();
        // A 760 Hz tone passes the 80 Hz high-pass nearly untouched.
        assert!(
            (rms_ac(&tone) - rms(&tone)).abs() < 0.01,
            "{} vs {}",
            rms_ac(&tone),
            rms(&tone)
        );
        // A settling step (the waking microphone) is mostly removed.
        let settle: Vec<u8> = (0..1600)
            .flat_map(|i| ((10_000.0 * (-(i as f32) / 600.0).exp()) as i16).to_le_bytes())
            .collect();
        assert!(rms(&settle) > 0.1);
        assert!(rms_ac(&settle) < 0.02, "{}", rms_ac(&settle));
    }

    #[test]
    fn loudness_scale_covers_speech_levels() {
        assert_eq!(loudness_from_rms(0.0), 0.0);
        // -46 dBFS and below is silence, -18 dBFS and above is full scale.
        assert!(loudness_from_rms(0.002) < 0.05);
        assert_eq!(loudness_from_rms(0.5), 1.0);
        assert_eq!(loudness_from_rms(0.126), 1.0);
        // Ordinary speech around -26 dBFS RMS lands in the upper range.
        let speech = loudness_from_rms(0.05);
        assert!((0.65..0.8).contains(&speech), "{speech}");
    }

    #[test]
    fn too_short_capture_emits_nothing() {
        assert!(run_segmenter(&tone(60, 0.4), true).is_empty());
    }
}
