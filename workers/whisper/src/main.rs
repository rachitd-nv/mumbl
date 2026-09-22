use anyhow::{Context, Result, bail};
use mumbl_asr::{WorkerRequest, WorkerResponse};
use mumbl_core::SpokenPiece;
use std::{
    fs,
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    process::Command,
};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
    WhisperVadContext, WhisperVadContextParams, WhisperVadParams,
};

/// Bytes per millisecond of 16 kHz mono s16le audio.
const BYTES_PER_MS: u64 = 32;

struct Engine {
    ctx: WhisperContext,
    state: WhisperState,
    /// Silero VAD, when the model is installed. The audio is trimmed to the
    /// detected speech envelope before encoding, which shortens work and avoids
    /// the classic hallucinations ("Thank you.") on silence.
    ///
    /// whisper.cpp only applies its built-in VAD in `whisper_full`, not in the
    /// per-state entry point that `whisper-rs` uses, so it is run explicitly here.
    vad: Option<WhisperVadContext>,
    threads: i32,
}

/// Silence kept around the detected speech envelope.
const VAD_PAD_MS: usize = 150;

/// Returns the speech envelope `(start_sample, end_sample)` or `None` when the
/// clip contains no speech at all.
fn speech_envelope(vad: &mut WhisperVadContext, audio: &[f32]) -> Result<Option<(usize, usize)>> {
    let mut params = WhisperVadParams::default();
    params.set_threshold(0.5);
    params.set_min_speech_duration(200);
    params.set_min_silence_duration(150);
    params.set_speech_pad(30);
    let segments = vad
        .segments_from_samples(params, audio)
        .map_err(|error| anyhow::anyhow!("voice activity detection failed: {error}"))?;
    let count = segments.num_segments();
    if count == 0 {
        return Ok(None);
    }
    // VAD timestamps are centiseconds.
    let to_sample = |cs: f32| ((cs as f64 / 100.0) * 16_000.0) as usize;
    let first = segments.get_segment_start_timestamp(0).unwrap_or(0.0);
    let last = segments
        .get_segment_end_timestamp(count - 1)
        .unwrap_or(audio.len() as f32 / 160.0);
    let pad = VAD_PAD_MS * 16;
    let start = to_sample(first).saturating_sub(pad);
    let end = (to_sample(last) + pad).min(audio.len());
    if end <= start {
        return Ok(None);
    }
    Ok(Some((start, end)))
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--model")) {
        bail!("usage: mumbl-whisper-worker --model PATH")
    }
    let model = PathBuf::from(args.next().context("model path missing")?);
    verify_cuda_runtime()?;
    select_discrete_vulkan_gpu();
    let mut context_params = WhisperContextParameters::default();
    context_params.flash_attn(cfg!(any(feature = "cuda", feature = "vulkan")));
    let ctx = WhisperContext::new_with_params(model.to_string_lossy().as_ref(), context_params)
        .context("load Whisper model")?;
    // One long-lived decoding state: creating it allocates ~330 MB of KV and
    // compute buffers, so doing that per request added a fixed cost to every
    // dictation. `whisper_full` resets the state's results on each call.
    let state = ctx.create_state().context("create Whisper state")?;
    let threads = std::thread::available_parallelism()
        .map(|count| count.get().clamp(2, 8) as i32)
        .unwrap_or(4);
    let vad = mumbl_asr::installed_vad_model().and_then(|path| {
        let mut vad_params = WhisperVadContextParams::default();
        vad_params.set_n_threads(threads.min(4));
        vad_params.set_use_gpu(false);
        match WhisperVadContext::new(path.to_string_lossy().as_ref(), vad_params) {
            Ok(vad) => Some(vad),
            Err(error) => {
                eprintln!(
                    "mumbl-whisper-worker: VAD model failed to load ({error}); continuing without it"
                );
                None
            }
        }
    });
    let mut engine = Engine {
        ctx,
        state,
        vad,
        threads,
    };
    eprintln!(
        "mumbl-whisper-worker: vad {}",
        if engine.vad.is_some() {
            "silero"
        } else {
            "off (install with `mumblctl install-model silero-vad`)"
        }
    );
    write_response(&WorkerResponse {
        id: 0,
        chunk: None,
        ok: true,
        text: if cfg!(feature = "cuda") {
            "ready:cuda"
        } else if cfg!(feature = "vulkan") {
            "ready:vulkan"
        } else {
            "ready:cpu"
        }
        .into(),
        error: None,
    })?;
    for line in io::stdin().lock().lines() {
        let line = line?;
        let request: WorkerRequest = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(error) => {
                write_response(&WorkerResponse {
                    id: 0,
                    chunk: None,
                    ok: false,
                    text: String::new(),
                    error: Some(error.to_string()),
                })?;
                continue;
            }
        };
        let response = match transcribe(&mut engine, &request) {
            Ok(text) => WorkerResponse {
                id: request.id,
                chunk: request.chunk,
                ok: true,
                text,
                error: None,
            },
            Err(error) => {
                // A failed run may leave the state half-updated; start fresh so the
                // next request does not inherit it.
                if let Ok(fresh) = engine.ctx.create_state() {
                    engine.state = fresh;
                }
                WorkerResponse {
                    id: request.id,
                    chunk: request.chunk,
                    ok: false,
                    text: String::new(),
                    error: Some(format!("{error:#}")),
                }
            }
        };
        write_response(&response)?;
    }
    Ok(())
}

#[cfg(feature = "cuda")]
fn verify_cuda_runtime() -> Result<()> {
    #[link(name = "cudart")]
    unsafe extern "C" {
        fn cudaGetDeviceCount(count: *mut std::ffi::c_int) -> std::ffi::c_int;
    }

    let mut devices = 0;
    let code = unsafe { cudaGetDeviceCount(&mut devices) };
    if code != 0 || devices < 1 {
        bail!("CUDA runtime probe failed (error {code}, devices {devices})")
    }
    Ok(())
}

#[cfg(not(feature = "cuda"))]
fn verify_cuda_runtime() -> Result<()> {
    Ok(())
}

fn select_discrete_vulkan_gpu() {
    if !cfg!(feature = "vulkan") || std::env::var_os("GGML_VK_VISIBLE_DEVICES").is_some() {
        return;
    }
    let Ok(output) = Command::new("vulkaninfo").arg("--summary").output() else {
        return;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut current = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(index) = trimmed
            .strip_prefix("GPU")
            .and_then(|value| value.strip_suffix(':'))
            .and_then(|value| value.parse::<usize>().ok())
        {
            current = Some(index);
        } else if trimmed.contains("PHYSICAL_DEVICE_TYPE_DISCRETE_GPU")
            && let Some(index) = current
        {
            // This executes before Whisper creates worker threads.
            unsafe { std::env::set_var("GGML_VK_VISIBLE_DEVICES", index.to_string()) };
            return;
        }
    }
}

/// Reads the requested byte range (or the whole file) of raw s16le audio.
fn read_audio_range(request: &WorkerRequest) -> Result<Vec<u8>> {
    let mut file = fs::File::open(&request.audio_path).context("open captured audio")?;
    let total = file.metadata()?.len();
    let offset = request.byte_offset.unwrap_or(0);
    if !offset.is_multiple_of(2) {
        bail!("audio byte offset must be even")
    }
    if offset > total {
        bail!("audio byte offset is past the end of the capture")
    }
    let length = request
        .byte_length
        .unwrap_or(total - offset)
        .min(total - offset);
    let length = length - length % 2;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0_u8; length as usize];
    file.read_exact(&mut bytes).context("read captured audio")?;
    Ok(bytes)
}

fn transcribe(engine: &mut Engine, request: &WorkerRequest) -> Result<String> {
    let bytes = read_audio_range(request)?;
    if bytes.len() < (100 * BYTES_PER_MS) as usize {
        // Under 100 ms there is nothing Whisper can do; report silence.
        return Ok(String::new());
    }
    let audio: Vec<f32> = bytes
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
        .collect();
    let (audio, offset_ms) = match engine.vad.as_mut() {
        Some(vad) => match speech_envelope(vad, &audio)? {
            None => return Ok(String::new()),
            Some((start, end)) => (&audio[start..end], (start / 16) as i64),
        },
        None => (&audio[..], 0),
    };
    let mut params = FullParams::new(SamplingStrategy::BeamSearch {
        beam_size: 5,
        patience: -1.0,
    });
    params.set_n_threads(engine.threads);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    params.set_no_context(true);
    params.set_single_segment(false);
    params.set_suppress_nst(true);
    params.set_temperature(0.0);
    if let Some(language) = request.language.as_deref() {
        params.set_language(Some(language));
    }
    if let Some(prompt) = request
        .initial_prompt
        .as_deref()
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
    {
        // Whisper keeps the last ~224 tokens of the prompt; pass the tail.
        let tail: String = prompt
            .chars()
            .rev()
            .take(600)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        params.set_initial_prompt(&tail);
    }
    engine
        .state
        .full(params, audio)
        .context("run transcription")?;
    let state = &engine.state;
    let count = state.full_n_segments();
    let mut pieces = Vec::with_capacity(count as usize);
    for i in 0..count {
        let segment = state.get_segment(i).context("read Whisper segment")?;
        let text = segment
            .to_str_lossy()
            .map_err(|error| anyhow::anyhow!("decode Whisper segment: {error}"))?
            .into_owned();
        // Whisper timestamps are in centiseconds.
        pieces.push(SpokenPiece {
            start_ms: segment.start_timestamp() * 10 + offset_ms,
            end_ms: segment.end_timestamp() * 10 + offset_ms,
            text,
        });
    }
    Ok(mumbl_core::join_pieces(&pieces))
}

fn write_response(response: &WorkerResponse) -> Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, response)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}
