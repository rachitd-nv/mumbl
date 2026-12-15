#[cfg(feature = "cuda")]
use anyhow::bail;
use anyhow::{Context, Result};
use mumbl_asr::{WorkerRequest, worker};
use mumbl_core::SpokenPiece;
use std::process::Command;
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
    WhisperVadContext, WhisperVadContextParams, WhisperVadParams,
};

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
    /// Language auto-detected for a dictation, keyed by its request id.
    detected: Option<(u64, &'static str)>,
}

/// Speech needed before a detected language is kept for the rest of a
/// dictation; detection on 1–1.5 s phrases often picks the wrong language.
const LOCK_LANGUAGE_SAMPLES: usize = 3 * 16_000;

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
    let model = worker::model_argument()?;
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
        detected: None,
    };
    eprintln!(
        "mumbl-whisper-worker: vad {}",
        if engine.vad.is_some() {
            "silero"
        } else {
            "off (install with `mumblctl install-model silero-vad`)"
        }
    );
    let backend = if cfg!(feature = "cuda") {
        "cuda"
    } else if cfg!(feature = "vulkan") {
        "vulkan"
    } else {
        "cpu"
    };
    worker::serve(backend, |request| {
        let result = transcribe(&mut engine, request);
        // Never reuse a partially updated decoder after a failure.
        if result.is_err()
            && let Ok(fresh) = engine.ctx.create_state()
        {
            engine.state = fresh;
        }
        result
    })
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
    let audio = worker::read_audio(request)?;
    if audio.is_empty() {
        return Ok(String::new());
    }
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
    // whisper.cpp defaults to "en"; None must reach it as null to auto-detect.
    // Keep a confident detection for the dictation: short chunks misdetect (an
    // English "Thanks." reads as German) and each detection encodes twice.
    let detected = engine
        .detected
        .filter(|(id, _)| *id == request.id)
        .map(|(_, language)| language);
    params.set_language(request.language.as_deref().or(detected));
    let prompt_tokens = prompt_tokens(&engine.ctx, request)?;
    if !prompt_tokens.is_empty() {
        params.set_tokens(&prompt_tokens);
    }
    engine
        .state
        .full(params, audio)
        .context("run transcription")?;
    if request.language.is_none() && detected.is_none() && audio.len() >= LOCK_LANGUAGE_SAMPLES {
        engine.detected = whisper_rs::get_lang_str(engine.state.full_lang_id_from_state())
            .map(|l| (request.id, l));
    }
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
    use std::path::PathBuf;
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

#[cfg(test)]
mod language_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// espeak speech, resampled from its 22.05 kHz WAV to the worker's 16 kHz s16le.
    fn speech(dir: &Path, voice: &str, text: &str) -> PathBuf {
        let wav = Command::new("espeak")
            .args(["-v", voice, "--stdout", text])
            .output()
            .expect("install espeak")
            .stdout;
        let samples: Vec<&[u8]> = wav[44..].chunks_exact(2).collect();
        let raw: Vec<u8> = (0..samples.len() * 16_000 / 22_050)
            .flat_map(|i| samples[i * 22_050 / 16_000].to_vec())
            .collect();
        let path = dir.join(format!("{}.raw", text.len()));
        std::fs::write(&path, raw).unwrap();
        path
    }

    #[test]
    #[ignore = "requires an installed large-v3-turbo-q5_0 model and espeak"]
    fn no_language_auto_detects_once_per_dictation() {
        let ctx = WhisperContext::new_with_params(
            mumbl_asr::model_path("large-v3-turbo-q5_0")
                .to_string_lossy()
                .as_ref(),
            WhisperContextParameters::default(),
        )
        .expect("install the large-v3-turbo-q5_0 model");
        let state = ctx.create_state().unwrap();
        let mut engine = Engine {
            ctx,
            state,
            vad: None,
            threads: 8,
            detected: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let german = "Guten Morgen, ich möchte heute eine Nachricht an meinen Bruder schreiben.";
        // (dictation id, voice, speech, expected language and word; None: unchecked)
        for (id, voice, text, expected) in [
            (
                1,
                "es",
                "Hola, hoy quiero escribir un mensaje a mi hermana sobre la cena del sábado.",
                Some(("es", "hermana")),
            ),
            (2, "de", german, Some(("de", "Nachricht"))),
            (
                3,
                "en",
                "I would like to schedule a meeting with the team tomorrow morning.",
                Some(("en", "meeting")),
            ),
            // Alone this short chunk is detected as German; it keeps dictation 3's English.
            (3, "en", "Thanks.", Some(("en", "Thanks"))),
            // A short first chunk may be misdetected, so it must not decide the dictation.
            (4, "de", "Hallo Tim, okay.", None),
            (4, "de", german, Some(("de", "Nachricht"))),
        ] {
            let request = WorkerRequest::whole_file(id, speech(dir.path(), voice, text), None);
            let text = transcribe(&mut engine, &request).unwrap();
            let detected = whisper_rs::get_lang_str(engine.state.full_lang_id_from_state());
            if let Some((language, word)) = expected {
                assert_eq!(detected, Some(language), "{text}");
                assert!(text.contains(word), "{text}");
            }
        }
    }
}
