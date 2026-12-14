use anyhow::{Context, Result};
use mumbl_asr::{WorkerRequest, worker};
use transcribe_cpp::{
    Backend, Model, ModelOptions, RunOptions, Session, SessionOptions, TimestampKind, VadOptions,
    VadSession, VadSessionOptions,
};

fn main() -> Result<()> {
    let path = worker::model_argument()?;
    // The native logger can include user vocabulary in diagnostics.
    transcribe_cpp::disable_logging();
    let options = ModelOptions {
        backend: if cfg!(feature = "cuda") {
            Backend::Cuda
        } else if cfg!(feature = "vulkan") {
            Backend::Vulkan
        } else {
            Backend::Cpu
        },
        ..Default::default()
    };
    let model = Model::load_with(path, &options).context("load Parakeet model")?;
    let mut session = model
        .session_with(&SessionOptions {
            n_threads: if cfg!(any(feature = "cuda", feature = "vulkan")) {
                1
            } else {
                0
            },
            ..Default::default()
        })
        .context("create Parakeet session")?;
    if cfg!(any(feature = "cuda", feature = "vulkan")) {
        // Loading weights alone doesn't prove a packaged GPU kernel can run
        // on this device. Fail before the handshake so auto can try CPU.
        session
            .run(
                &vec![0.; 16_000],
                &RunOptions {
                    timestamps: TimestampKind::None,
                    ..Default::default()
                },
            )
            .context("warm up Parakeet on the GPU")?;
    }
    let mut vad = mumbl_asr::installed_vad_model().and_then(|path| {
        let options = ModelOptions {
            backend: Backend::Cpu,
            ..Default::default()
        };
        Model::load_with(path, &options)
            .and_then(|model| model.vad_session_with(&VadSessionOptions { n_threads: 1 }))
            .map_err(|err| eprintln!("Could not load Silero, using level detection: {err}"))
            .ok()
    });
    worker::serve(&model.backend(), |request| {
        transcribe(&mut session, vad.as_mut(), request)
    })
}

fn run_options(request: &WorkerRequest) -> RunOptions {
    // Unified English can bias the decoder toward terms. It has no free-form
    // prompt slot for screen text or the transcript of an earlier chunk.
    RunOptions {
        timestamps: TimestampKind::None,
        vocabulary: request
            .vocabulary
            .iter()
            .map(|term| term.trim())
            .filter(|term| !term.is_empty() && !term.contains('\0'))
            .map(str::to_owned)
            .collect(),
        ..Default::default()
    }
}

fn speech<'a>(audio: &'a [f32], vad: Option<&mut VadSession>) -> Result<&'a [f32]> {
    if audio.is_empty() {
        return Ok(&[]);
    }
    let Some(vad) = vad else {
        // Without Silero, require at least one 20 ms frame above -54 dBFS.
        // Short, very quiet clips can otherwise be decoded as “Yeah.”
        let audible = audio
            .chunks_exact(320)
            .any(|frame| frame.iter().map(|x| x * x).sum::<f32>() > 320. * 0.002 * 0.002);
        return Ok(if audible { audio } else { &[] });
    };
    let options = VadOptions {
        min_speech_ms: 150,
        min_silence_ms: 150,
        speech_pad_ms: 180,
        ..Default::default()
    };
    let segments = vad.run(audio, &options).context("detect speech")?.segments;
    let (Some(first), Some(last)) = (segments.first(), segments.last()) else {
        return Ok(&[]);
    };
    // Keep the entire onset and release of single words.
    if audio.len() < 16_000 {
        return Ok(audio);
    }
    audio
        .get(first.start_sample as usize..last.end_sample as usize)
        .context("invalid speech range")
}

fn transcribe(
    session: &mut Session,
    vad: Option<&mut VadSession>,
    request: &WorkerRequest,
) -> Result<String> {
    let samples = worker::read_audio(request)?;
    let audio = speech(&samples, vad)?;
    if audio.is_empty() {
        return Ok(String::new());
    }
    // Single words can start or end right at the capture boundary. Give the
    // encoder 300 ms of context on both sides, only after detecting speech.
    let mut padded;
    let audio = if audio.len() < 16_000 {
        const PAD: usize = 4800;
        padded = vec![0.; audio.len() + 2 * PAD];
        padded[PAD..PAD + audio.len()].copy_from_slice(audio);
        &padded[..]
    } else {
        audio
    };
    let mut options = run_options(request);
    let output = match session.run(audio, &options) {
        // A saved term can be a reserved token in this tokenizer (e.g.
        // <blank>). A rejected vocabulary must never cost a dictation.
        Err(transcribe_cpp::Error::InvalidArgument(_)) if !options.vocabulary.is_empty() => {
            options.vocabulary.clear();
            session.run(audio, &options)
        }
        result => result,
    }
    .context("transcribe English speech")?;
    Ok(output.text.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_quiet_takes_even_when_silero_is_unavailable() {
        let mut audio = vec![35. / 32768.; 16_000];
        for n in [0, 4000, 8000, 16000] {
            assert!(speech(&audio[..n], None).unwrap().is_empty());
        }
        audio[3200..6400].fill(0.01);
        assert_eq!(speech(&audio, None).unwrap().len(), audio.len());
    }

    #[test]
    fn uses_vocabulary_without_replaying_context_or_a_foreign_language() {
        let mut request = WorkerRequest::whole_file(1, "unused".into(), Some("fr".into()));
        request.vocabulary = vec!["  Mumbl ".into(), "".into(), "invalid\0input".into()];
        request.screen_context = Some("Window".into());
        request.initial_prompt = Some("Earlier sentence.".into());
        let options = run_options(&request);
        assert_eq!(options.vocabulary, ["Mumbl"]);
        assert_eq!(options.language, None);
        assert_eq!(options.prompt, None);
        assert_eq!(options.prefix, None);
    }
}
