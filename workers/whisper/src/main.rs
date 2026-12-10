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
    // On a 24-core 285K, 8→16 threads cut CPU latency 27%; 24 added nothing but tail stalls.
    let threads = std::thread::available_parallelism()
        .map(|count| count.get().clamp(2, 16) as i32)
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

/// Budget actual tokens for vocabulary, screen text and recent raw speech.
fn prompt_tokens(ctx: &WhisperContext, request: &WorkerRequest) -> Result<Vec<i32>> {
    // Do not seed recognition with invented speech: Whisper can emit the
    // example itself instead of transcribing the recording.
    // whisper.cpp reserves one slot for the previous-context marker.
    let budget = (ctx.n_text_ctx() as usize / 2).min(224).saturating_sub(1);
    let mut prompt_tokens = Vec::new();
    let terms: Vec<&str> = request
        .vocabulary
        .iter()
        .map(|term| term.trim())
        .filter(|term| !term.is_empty())
        .collect();
    if !terms.is_empty() {
        // Whisper continues the prompt's spelling, so listing terms biases
        // recognition toward them. Keep a third of the budget for context.
        let glossary = format!("{}. ", terms.join(", "));
        let mut glossary_tokens = tokenize(ctx, &glossary).context("tokenize vocabulary")?;
        glossary_tokens.truncate((budget * 2 / 3).saturating_sub(prompt_tokens.len()));
        prompt_tokens.extend(glossary_tokens);
    }
    if let Some(screen) = request
        .screen_context
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        // Names on screen help like vocabulary; recent speech keeps priority
        // for the final sixth of the budget.
        let mut screen_tokens =
            tokenize(ctx, &format!("{} ", screen.trim())).context("tokenize screen context")?;
        screen_tokens.truncate((budget * 5 / 6).saturating_sub(prompt_tokens.len()));
        prompt_tokens.extend(screen_tokens);
    }
    if let Some(prompt) = request
        .initial_prompt
        .as_deref()
        .filter(|p| !p.trim().is_empty())
    {
        // A bounded suffix avoids tokenizing an entire long recording repeatedly.
        let tail: String = prompt
            .chars()
            .rev()
            .take(2048)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let context = tokenize(ctx, &tail).context("tokenize transcript context")?;
        append_recent_context(&mut prompt_tokens, &context, budget);
    }
    Ok(prompt_tokens)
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
    // best_of only applies to temperature fallback; 5 matches whisper.cpp's default.
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 5 });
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
    let prompt_tokens = prompt_tokens(&engine.ctx, request)?;
    if !prompt_tokens.is_empty() {
        params.set_tokens(&prompt_tokens);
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

/// Tokenize without a token cap the text can exceed: whisper-rs 0.16 treats
/// only `-1` as an error, so an overflow (`-N`) would set a bogus length.
/// Byte-level BPE never yields more tokens than bytes.
fn tokenize(ctx: &WhisperContext, text: &str) -> Result<Vec<i32>> {
    Ok(ctx.tokenize(text, text.len() + 1)?)
}

/// Preserve the style prefix and retain only the newest continuity tokens.
fn append_recent_context(prompt: &mut Vec<i32>, context: &[i32], budget: usize) {
    prompt.truncate(budget);
    let keep = budget.saturating_sub(prompt.len()).min(context.len());
    prompt.extend_from_slice(&context[context.len() - keep..]);
}

#[cfg(test)]
mod prompt_tests {
    use super::*;
    #[test]
    fn chunk_reads_complete_samples_within_capture_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.raw");
        fs::write(&path, [1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let mut request = WorkerRequest::whole_file(1, path, None);
        assert_eq!(
            read_audio_range(&request).unwrap(),
            [1, 2, 3, 4, 5, 6, 7, 8]
        );
        request.byte_offset = Some(2);
        request.byte_length = Some(3);
        assert_eq!(read_audio_range(&request).unwrap(), [3, 4]);
        request.byte_length = Some(99);
        assert_eq!(read_audio_range(&request).unwrap(), [3, 4, 5, 6, 7, 8]);
        request.byte_offset = Some(3);
        assert!(read_audio_range(&request).is_err());
        request.byte_offset = Some(10);
        assert!(read_audio_range(&request).is_err());
    }

    #[test]
    #[ignore = "requires an installed tiny.en model"]
    fn long_vocabulary_and_screen_context_build_a_bounded_prompt() {
        let ctx = WhisperContext::new_with_params(
            mumbl_asr::model_path("tiny.en").to_string_lossy().as_ref(),
            WhisperContextParameters::default(),
        )
        .expect("install the tiny.en model");
        let mut request = WorkerRequest::whole_file(1, PathBuf::from("unused.raw"), None);
        // Both inputs tokenize past whisper-rs's old 1024-token cap.
        request.vocabulary = (0..400).map(|i| format!("Kubernetes{i}xq")).collect();
        request.screen_context = Some("表情😀".repeat(300));
        request.initial_prompt = Some("earlier words ".repeat(400));
        let prompt = prompt_tokens(&ctx, &request).unwrap();
        assert!(
            !prompt.is_empty() && prompt.len() <= 223,
            "{}",
            prompt.len()
        );
        assert!(prompt.iter().all(|&t| (0..ctx.n_vocab()).contains(&t)));
        for text in ["", "表情😀"] {
            assert!(tokenize(&ctx, text).unwrap().len() <= text.len());
        }
    }

    #[test]
    fn long_context_keeps_style_and_recent_words() {
        let mut prompt = vec![1000, 1001];
        let context: Vec<i32> = (0..1000).collect();
        append_recent_context(&mut prompt, &context, 223);
        assert_eq!(prompt.len(), 223);
        assert_eq!(&prompt[..2], &[1000, 1001]);
        assert_eq!(&prompt[2..], &context[779..]);
        let mut no_style = Vec::new();
        append_recent_context(&mut no_style, &context, 223);
        assert_eq!(no_style, context[777..]);
        let mut first_chunk = vec![1000, 1001];
        append_recent_context(&mut first_chunk, &[], 223);
        assert_eq!(first_chunk, vec![1000, 1001]);
    }
}
