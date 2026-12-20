//! `mumblctl transcribe FILE`: offline transcription of a recording on disk.

use anyhow::{Context, Result, bail};
use mumbl_asr::{WorkerClient, WorkerRequest};
use std::{
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};
use symphonia::core::{
    audio::SampleBuffer, codecs::DecoderOptions, errors::Error as MediaError,
    formats::FormatOptions, io::MediaSourceStream, meta::MetadataOptions, probe::Hint,
};

pub const USAGE: &str = "usage: mumblctl transcribe FILE [--model NAME] [--language CODE] [--json]";
/// Exit code when the recording holds no speech.
pub const NO_SPEECH: i32 = 4;
const RATE: u32 = 16_000;
// shortcut: fixed 30 s pieces can split a word at a boundary; cut at pauses
// (as live dictation does) if users report it.
const CHUNK_BYTES: u64 = 30 * RATE as u64 * 2;

#[derive(Debug, PartialEq)]
pub struct Options {
    pub file: PathBuf,
    pub model: Option<String>,
    pub language: Option<String>,
    pub json: bool,
}

pub fn parse(args: &[String]) -> Result<Options> {
    let mut options = Options {
        file: PathBuf::new(),
        model: None,
        language: None,
        json: false,
    };
    let mut file = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => options.json = true,
            "--model" => options.model = Some(args.next().context(USAGE)?.clone()),
            "--language" => options.language = Some(args.next().context(USAGE)?.clone()),
            flag if flag.starts_with("--") => bail!(USAGE),
            path if file.is_none() => file = Some(PathBuf::from(path)),
            _ => bail!(USAGE),
        }
    }
    options.file = file.context(USAGE)?;
    Ok(options)
}

/// Transcribes with the saved model, language and vocabulary unless overridden.
/// Nothing is pasted, copied or written to History. Returns the exit code.
pub fn run(options: &Options) -> Result<i32> {
    let config = load_config()?;
    let model = options.model.clone().unwrap_or(config.model.clone());
    let model_file = mumbl_asr::verify_installed_model(&model).with_context(|| {
        format!("Model {model} is not usable. Run: mumblctl install-model {model}")
    })?;
    let language = if mumbl_asr::english_only(&model) {
        Some("en".to_owned())
    } else {
        options.language.clone().or(config.language.clone())
    };
    let dir = mumbl_platform::ensure_runtime_dir()?;
    let audio = tempfile::Builder::new()
        .prefix("transcribe-")
        .suffix(".raw")
        .tempfile_in(dir)?;
    decode_to_raw(&options.file, audio.path())?;
    let mut worker =
        without_stderr(|| WorkerClient::spawn_preferred(&model_file, config.compute_device))?;
    let text = transcribe_chunks(
        audio.path(),
        language.as_deref(),
        &config.vocabulary,
        |request| worker.transcribe(request),
    )?;
    if options.json {
        let json = serde_json::json!({ "text": text, "model": model, "language": language });
        println!("{json}");
    } else if !text.is_empty() {
        println!("{text}");
    }
    if text.is_empty() {
        eprintln!("No speech found in {}.", options.file.display());
        return Ok(NO_SPEECH);
    }
    Ok(0)
}

/// Runs `spawn` with stderr on /dev/null, so the worker it starts inherits
/// that instead of printing model-loading logs around the transcript.
fn without_stderr<T>(spawn: impl FnOnce() -> T) -> T {
    // SAFETY: plain fd calls on fds this function owns; stderr is restored
    // before returning, and mumblctl runs this on its only thread.
    unsafe {
        let saved = libc::dup(2);
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if saved < 0 || null < 0 {
            return spawn();
        }
        libc::dup2(null, 2);
        let result = spawn();
        libc::dup2(saved, 2);
        libc::close(saved);
        libc::close(null);
        result
    }
}

fn load_config() -> Result<mumbl_core::UserConfig> {
    let path = mumbl_platform::config_path();
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("Could not read the settings in {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(error) => Err(error.into()),
    }
}

/// Sends the 16 kHz capture to the worker in byte ranges and joins the text.
fn transcribe_chunks(
    audio: &Path,
    language: Option<&str>,
    vocabulary: &[String],
    mut transcribe: impl FnMut(&WorkerRequest) -> Result<String>,
) -> Result<String> {
    let length = std::fs::metadata(audio)?.len();
    let mut pieces: Vec<String> = Vec::new();
    for (index, offset) in (0..length).step_by(CHUNK_BYTES as usize).enumerate() {
        let mut request =
            WorkerRequest::whole_file(1, audio.to_owned(), language.map(str::to_owned));
        request.chunk = Some(index as u32);
        request.byte_offset = Some(offset);
        request.byte_length = Some(CHUNK_BYTES.min(length - offset));
        request.vocabulary = vocabulary.to_vec();
        // Whisper keeps casing and punctuation consistent across pieces.
        request.initial_prompt = pieces.last().cloned();
        let text = transcribe(&request)?;
        if !text.trim().is_empty() {
            pieces.push(text.trim().to_owned());
        }
    }
    Ok(pieces.join(" "))
}

/// Decodes any supported audio or video file into 16 kHz mono s16le,
/// streaming to `destination` so long recordings never sit in memory.
pub fn decode_to_raw(source: &Path, destination: &Path) -> Result<()> {
    let file =
        File::open(source).with_context(|| format!("Could not open {}", source.display()))?;
    let mut hint = Hint::new();
    if let Some(extension) = source.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    let unsupported = || {
        format!(
            "{} is not an audio or video format Mumbl can read",
            source.display()
        )
    };
    let mut format = symphonia::default::get_probe()
        .format(
            &hint,
            MediaSourceStream::new(Box::new(file), Default::default()),
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .with_context(unsupported)?
        .format;
    let track = format
        .default_track()
        .with_context(|| format!("{} has no audio track", source.display()))?;
    let track_id = track.id;
    let rate = track.codec_params.sample_rate.with_context(unsupported)?;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .with_context(unsupported)?;
    let mut out = BufWriter::new(File::create(destination)?);
    let mut resampler = Resampler::new(rate);
    let mut samples: Option<SampleBuffer<f32>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(MediaError::IoError(error))
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(error) => return Err(error).with_context(unsupported),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            // A damaged packet costs a few milliseconds, not the whole file.
            Err(MediaError::DecodeError(_)) => continue,
            Err(error) => return Err(error).with_context(unsupported),
        };
        let channels = decoded.spec().channels.count().max(1);
        let buffer = match &mut samples {
            Some(buffer) if buffer.capacity() >= decoded.capacity() * channels => buffer,
            _ => samples.insert(SampleBuffer::new(
                decoded.capacity() as u64,
                *decoded.spec(),
            )),
        };
        buffer.copy_interleaved_ref(decoded);
        for frame in buffer.samples().chunks_exact(channels) {
            let mono = frame.iter().sum::<f32>() / channels as f32;
            resampler.push(mono, |sample| {
                let value = (sample.clamp(-1., 1.) * 32767.) as i16;
                out.write_all(&value.to_le_bytes())
            })?;
        }
    }
    out.flush()?;
    Ok(())
}

/// Linear-interpolating converter from `rate` to 16 kHz, fed one sample at a time.
struct Resampler {
    step: f64,
    next: f64,
    index: u64,
    previous: f32,
}

impl Resampler {
    fn new(rate: u32) -> Self {
        Self {
            step: f64::from(rate) / f64::from(RATE),
            next: 0.,
            index: 0,
            previous: 0.,
        }
    }

    fn push(
        &mut self,
        sample: f32,
        mut emit: impl FnMut(f32) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let at = self.index as f64;
        while self.next <= at {
            // `next` lies between the previous input sample and this one.
            let weight = (1. - (at - self.next)) as f32;
            let value = if self.index == 0 {
                sample
            } else {
                self.previous + (sample - self.previous) * weight
            };
            emit(value)?;
            self.next += self.step;
        }
        self.previous = sample;
        self.index += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(path: &Path, rate: u32, channels: u16, frames: &[i16]) {
        let data = (frames.len() * 2) as u32;
        let mut bytes = Vec::new();
        bytes.extend(b"RIFF");
        bytes.extend((36 + data).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16_u32.to_le_bytes());
        bytes.extend(1_u16.to_le_bytes());
        bytes.extend(channels.to_le_bytes());
        bytes.extend(rate.to_le_bytes());
        bytes.extend((rate * u32::from(channels) * 2).to_le_bytes());
        bytes.extend((channels * 2).to_le_bytes());
        bytes.extend(16_u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data.to_le_bytes());
        for sample in frames {
            bytes.extend(sample.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }

    fn samples(path: &Path) -> Vec<i16> {
        std::fs::read(path)
            .unwrap()
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect()
    }

    #[test]
    fn parses_options_and_rejects_unknown_flags() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse(&args(&["talk.mp3", "--json", "--model", "base.en"])).unwrap(),
            Options {
                file: "talk.mp3".into(),
                model: Some("base.en".into()),
                language: None,
                json: true,
            }
        );
        for bad in [
            &[][..],
            &["--json"],
            &["a.wav", "b.wav"],
            &["a.wav", "--model"],
            &["a.wav", "--fast"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn decodes_stereo_44k_wav_into_16k_mono() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("talk.wav");
        // One second: left at +8000, right at +4000, so the mono mix is 6000.
        let frames: Vec<i16> = (0..44_100).flat_map(|_| [8000, 4000]).collect();
        wav(&source, 44_100, 2, &frames);
        let raw = dir.path().join("talk.raw");
        decode_to_raw(&source, &raw).unwrap();
        let mono = samples(&raw);
        assert!((15_990..=16_010).contains(&mono.len()), "{}", mono.len());
        assert!(mono.iter().all(|s| (5990..=6010).contains(s)));
    }

    #[test]
    fn resampling_interpolates_and_keeps_16k_unchanged() {
        let mut out = Vec::new();
        let mut same = Resampler::new(16_000);
        for s in [0.1, 0.2, 0.3] {
            same.push(s, |v| {
                out.push(v);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(out, [0.1, 0.2, 0.3]);
        let mut out = Vec::new();
        let mut down = Resampler::new(32_000);
        for s in [0., 1., 2., 3., 4.] {
            down.push(s, |v| {
                out.push(v);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(out, [0., 2., 4.]);
        let mut out = Vec::new();
        let mut up = Resampler::new(8000);
        for s in [0., 1., 2.] {
            up.push(s, |v| {
                out.push(v);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(out, [0., 0.5, 1., 1.5, 2.]);
    }

    #[test]
    fn unreadable_and_unsupported_files_fail_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("out.raw");
        let missing = decode_to_raw(&dir.path().join("none.wav"), &raw).unwrap_err();
        assert!(format!("{missing:#}").contains("Could not open"));
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, "not audio at all").unwrap();
        let unsupported = decode_to_raw(&text, &raw).unwrap_err();
        assert!(format!("{unsupported:#}").contains("not an audio or video format"));
        let empty = dir.path().join("empty.wav");
        std::fs::write(&empty, b"").unwrap();
        assert!(decode_to_raw(&empty, &raw).is_err());
    }

    #[test]
    fn long_audio_is_sent_in_30_second_ranges_with_the_previous_text() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("long.raw");
        // 70 s of 16 kHz s16le: pieces of 30 s, 30 s and 10 s.
        std::fs::write(&raw, vec![0_u8; 70 * 32_000]).unwrap();
        let mut seen = Vec::new();
        let text = transcribe_chunks(&raw, Some("de"), &["NeMo".into()], |request| {
            seen.push((
                request.chunk,
                request.byte_offset,
                request.byte_length,
                request.initial_prompt.clone(),
            ));
            assert_eq!(request.language.as_deref(), Some("de"));
            assert_eq!(request.vocabulary, ["NeMo"]);
            Ok(match request.chunk {
                Some(0) => " Hallo ".into(),
                Some(1) => String::new(),
                _ => "Welt.".into(),
            })
        })
        .unwrap();
        assert_eq!(text, "Hallo Welt.");
        assert_eq!(
            seen,
            [
                (Some(0), Some(0), Some(960_000), None),
                (Some(1), Some(960_000), Some(960_000), Some("Hallo".into())),
                (
                    Some(2),
                    Some(1_920_000),
                    Some(320_000),
                    Some("Hallo".into())
                ),
            ]
        );
        let silent = transcribe_chunks(&raw, None, &[], |_| Ok(String::new())).unwrap();
        assert!(silent.is_empty());
    }
}
