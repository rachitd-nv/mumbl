//! Shared process protocol and 16 kHz, mono, signed little-endian PCM input.
//! Keep the two native inference libraries in separate worker processes.
use crate::{WorkerRequest, WorkerResponse};
use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    path::PathBuf,
};

pub fn model_argument() -> Result<PathBuf> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--model")) {
        bail!("expected --model PATH")
    }
    Ok(PathBuf::from(args.next().context("model path missing")?))
}

/// Signal readiness only after the model and its decoding session have loaded.
pub fn serve(
    backend: &str,
    mut transcribe: impl FnMut(&WorkerRequest) -> Result<String>,
) -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    write_response(&mut stdout, 0, None, Ok(format!("ready:{backend}")))?;
    for line in stdin.lock().lines() {
        match serde_json::from_str::<WorkerRequest>(&line?) {
            Ok(request) => {
                write_response(&mut stdout, request.id, request.chunk, transcribe(&request))?
            }
            Err(error) => write_response(&mut stdout, 0, None, Err(error.into()))?,
        }
    }
    Ok(())
}

fn write_response(
    out: &mut impl Write,
    id: u64,
    chunk: Option<u32>,
    result: Result<String>,
) -> Result<()> {
    let response = WorkerResponse {
        id,
        chunk,
        ok: result.is_ok(),
        error: result.as_ref().err().map(|e| format!("{e:#}")),
        text: result.unwrap_or_default(),
    };
    serde_json::to_writer(&mut *out, &response)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

/// Clips under 100 ms are too short for recognition.
pub fn read_audio(request: &WorkerRequest) -> Result<Vec<f32>> {
    let bytes = read_audio_range(request)?;
    if bytes.len() < 1600 * 2 {
        return Ok(Vec::new());
    }
    Ok(bytes
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
        .collect())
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

#[cfg(test)]
mod tests {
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
    fn response_preserves_session_and_chunk_even_on_failure() {
        let mut buf = Vec::new();
        write_response(&mut buf, 9, Some(4), Err(anyhow::anyhow!("bad input"))).unwrap();
        assert!(buf.ends_with(b"\n"));
        let msg: WorkerResponse = serde_json::from_slice(&buf).unwrap();
        assert_eq!((msg.id, msg.chunk), (9, Some(4)));
        assert!(!msg.ok && msg.text.is_empty());
        assert_eq!(msg.error.as_deref(), Some("bad input"));
    }

    #[test]
    fn both_workers_receive_only_the_requested_normalised_samples() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.raw");
        let mut bytes = vec![0; 3204];
        bytes[2..6].copy_from_slice(&[0, 128, 0, 64]);
        fs::write(&path, bytes).unwrap();
        let mut request = WorkerRequest::whole_file(1, path, None);
        request.byte_offset = Some(2);
        request.byte_length = Some(3198);
        assert!(read_audio(&request).unwrap().is_empty());
        request.byte_length = Some(3200);
        let audio = read_audio(&request).unwrap();
        assert_eq!(audio.len(), 1600);
        assert_eq!(&audio[0..2], &[-1., 0.5]);
    }
}
