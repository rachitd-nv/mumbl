pub mod worker;

use anyhow::{Context, Result, bail};
pub use mumbl_core::{ComputeDevice, DEFAULT_MODEL, PARAKEET_MODEL};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

pub const WHISPER_TURBO_Q5: &str = "large-v3-turbo-q5_0";
pub const PARAKEET_V3_MODEL: &str = "parakeet-tdt-0.6b-v3";
pub const PARAKEET_ULTRA_MODEL: &str = "parakeet-ultra";

/// A transcribe.cpp model, pinned to one Hugging Face revision and digest.
struct ParakeetFile {
    name: &'static str,
    repo: &'static str,
    revision: &'static str,
    file: &'static str,
    sha256: &'static str,
}

const PARAKEET_FILES: &[ParakeetFile] = &[
    ParakeetFile {
        name: PARAKEET_MODEL,
        repo: "parakeet-unified-en-0.6b-gguf",
        revision: "7e948f21b7bdbac698d3318db9d350f1096f3b6c",
        file: "parakeet-unified-en-0.6b-Q8_0.gguf",
        sha256: "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
    },
    ParakeetFile {
        name: PARAKEET_V3_MODEL,
        repo: "parakeet-tdt-0.6b-v3-gguf",
        revision: "d8d8c32cb2017c57e5307767343e97870f8a7f53",
        file: "parakeet-tdt-0.6b-v3-Q8_0.gguf",
        sha256: "5859f77944efcd8eafa23a6350731960b2b55b2203df51f319665c807d802cc7",
    },
    ParakeetFile {
        name: PARAKEET_ULTRA_MODEL,
        repo: "parakeet-ultra-gguf",
        revision: "a1539be1b849ea7463b88343e5277b373d0c4ea9",
        file: "parakeet-ultra-Q8_0.gguf",
        sha256: "007a59761e9258779f189df396b50d12b83bb5b79e66df4b955c230d2f2a0a59",
    },
];

fn parakeet_by_name(name: &str) -> Option<&'static ParakeetFile> {
    let name = canonical_model_name(name);
    PARAKEET_FILES.iter().find(|p| p.name == name)
}

fn parakeet_by_path(path: &Path) -> Option<&'static ParakeetFile> {
    let file = path.file_name()?;
    PARAKEET_FILES.iter().find(|p| file == p.file)
}

/// Parakeet models run on the transcribe.cpp worker, which takes a
/// vocabulary but no text prompt.
pub fn is_parakeet(name: &str) -> bool {
    parakeet_by_name(name).is_some()
}

/// Silero voice activity detection model used by the worker to trim silence
/// and skip hallucination-prone empty audio. Installed on demand with
/// `mumblctl install-model silero-vad`.
pub const VAD_MODEL: &str = "silero-v5.1.2";
const VAD_MODEL_ALIASES: &[&str] = &["silero-vad", "vad", VAD_MODEL];

#[derive(Debug, Clone, Copy)]
pub struct ModelProfile {
    pub name: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub approximate_size: &'static str,
    /// Recognises languages other than English.
    pub multilingual: bool,
    /// The first choice when the language filter includes this model.
    pub recommended: bool,
}

/// The speech models offered in Settings.
pub const MODEL_PROFILES: &[ModelProfile] = &[
    ModelProfile {
        name: PARAKEET_MODEL,
        label: "Parakeet Unified",
        description: "Fast English dictation with punctuation.",
        approximate_size: "731 MB",
        multilingual: false,
        recommended: true,
    },
    ModelProfile {
        name: WHISPER_TURBO_Q5,
        label: "Whisper Turbo Q5",
        description: "A smaller Turbo model for everyday dictation.",
        approximate_size: "574 MB",
        multilingual: true,
        recommended: false,
    },
    ModelProfile {
        name: "tiny.en",
        label: "Whisper Tiny",
        description: "The smallest Whisper model.",
        approximate_size: "75 MB",
        multilingual: false,
        recommended: false,
    },
    ModelProfile {
        name: "base.en",
        label: "Whisper Base",
        description: "A balance of speed and accuracy on a CPU.",
        approximate_size: "142 MB",
        multilingual: false,
        recommended: false,
    },
    ModelProfile {
        name: "small.en",
        label: "Whisper Small",
        description: "More accurate than Base, with a longer wait.",
        approximate_size: "466 MB",
        multilingual: false,
        recommended: false,
    },
    ModelProfile {
        name: "medium.en",
        label: "Whisper Medium",
        description: "Fewer errors than Small. Faster with a GPU.",
        approximate_size: "1.5 GB",
        multilingual: false,
        recommended: false,
    },
    ModelProfile {
        name: "large-v3-turbo",
        label: "Whisper Turbo",
        description: "Shorter waits after you stop speaking.",
        approximate_size: "1.6 GB",
        multilingual: true,
        recommended: false,
    },
    ModelProfile {
        name: "large-v3",
        label: "Whisper Large v3",
        description: "Fewer errors, with a longer wait for text.",
        approximate_size: "3.1 GB",
        multilingual: true,
        recommended: false,
    },
    ModelProfile {
        name: PARAKEET_V3_MODEL,
        label: "Parakeet v3",
        description: "Fast dictation that detects the language.",
        approximate_size: "740 MB",
        multilingual: true,
        recommended: false,
    },
    ModelProfile {
        name: PARAKEET_ULTRA_MODEL,
        label: "Parakeet Ultra",
        description: "Parakeet v3 retrained for fewer errors.",
        approximate_size: "740 MB",
        multilingual: true,
        recommended: false,
    },
];

/// Multilingual Whisper models that `mumblctl` installs and switches to but
/// Settings does not offer.
pub const UNLISTED_MODELS: &[&str] = &["tiny", "base", "small", "medium"];

/// Maps user-facing aliases such as `silero-vad` to the canonical model name.
pub fn canonical_model_name(name: &str) -> &str {
    if VAD_MODEL_ALIASES.contains(&name) {
        VAD_MODEL
    } else if name == "parakeet" {
        PARAKEET_MODEL
    } else {
        name
    }
}

pub fn english_only(name: &str) -> bool {
    let name = canonical_model_name(name);
    MODEL_PROFILES
        .iter()
        .find(|p| p.name == name)
        .map_or_else(|| name.ends_with(".en"), |p| !p.multilingual)
}

pub fn model_path(name: &str) -> PathBuf {
    let dir = mumbl_platform::model_dir();
    match parakeet_by_name(name) {
        Some(parakeet) => dir.join(parakeet.file),
        None => dir.join(format!("ggml-{}.bin", canonical_model_name(name))),
    }
}

fn is_parakeet_file(path: &Path) -> bool {
    parakeet_by_path(path).is_some()
}

pub fn vad_model_path() -> PathBuf {
    model_path(VAD_MODEL)
}

/// Returns the VAD model path when it is installed.
pub fn installed_vad_model() -> Option<PathBuf> {
    let path = vad_model_path();
    path.is_file().then_some(path)
}

fn minimum_model_size(name: &str) -> u64 {
    if canonical_model_name(name) == VAD_MODEL {
        // The Silero model is under 1 MB.
        500_000
    } else {
        1_000_000
    }
}

pub fn model_url(name: &str) -> Result<String> {
    const ALLOWED: &[&str] = &[
        "tiny.en",
        "base.en",
        "small.en",
        "medium.en",
        "large-v3-turbo",
        WHISPER_TURBO_Q5,
        "large-v3",
    ];
    let name = canonical_model_name(name);
    if let Some(p) = parakeet_by_name(name) {
        return Ok(format!(
            "https://huggingface.co/handy-computer/{}/resolve/{}/{}",
            p.repo, p.revision, p.file
        ));
    }
    if name == VAD_MODEL {
        return Ok(format!(
            "https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-{name}.bin"
        ));
    }
    if !ALLOWED.contains(&name) && !UNLISTED_MODELS.contains(&name) {
        bail!("unsupported model name: {name}")
    }
    Ok(format!(
        "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{name}.bin"
    ))
}

/// Both recognisers use the small Silero model to reject quiet recordings.
/// A failed VAD download is not fatal.
pub fn install_model(name: &str) -> Result<PathBuf> {
    let name = canonical_model_name(name);
    let path = install_one_model(name)?;
    if name != VAD_MODEL
        && installed_vad_model().is_none()
        && let Err(error) = install_one_model(VAD_MODEL)
    {
        eprintln!("Silero voice activity model not installed: {error:#}");
    }
    Ok(path)
}

fn install_one_model(name: &str) -> Result<PathBuf> {
    let url = model_url(name)?;
    let minimum_size = minimum_model_size(name);
    let destination = model_path(name);
    if verify_model_path(&destination, minimum_size).is_ok() {
        return Ok(destination);
    }
    download_verified_model(&url, &destination, minimum_size)
}

fn download_verified_model(url: &str, destination: &Path, minimum_size: u64) -> Result<PathBuf> {
    fs::create_dir_all(destination.parent().context("model path has no parent")?)?;
    let partial = destination.with_added_extension("partial");
    let expected_digest = match parakeet_by_path(destination) {
        Some(parakeet) => parakeet.sha256.to_owned(),
        None => remote_sha256(url)?,
    };
    if destination.is_file()
        && destination.metadata()?.len() >= minimum_size
        && sha256_file(destination)? == expected_digest
    {
        fs::write(
            destination.with_added_extension("sha256"),
            format!("{expected_digest}\n"),
        )?;
        return Ok(destination.to_path_buf());
    }
    let status = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--retry",
            "4",
            "--connect-timeout",
            "15",
            "--max-time",
            "900",
            "--continue-at",
            "-",
            "--output",
        ])
        .arg(&partial)
        .arg(url)
        .status()
        .context("start model download with curl")?;
    if !status.success() {
        bail!("model download failed")
    }
    if partial.metadata()?.len() < minimum_size {
        bail!("downloaded model is unexpectedly small")
    }
    let digest = sha256_file(&partial)?;
    if digest != expected_digest {
        let _ = fs::remove_file(&partial);
        bail!("model checksum mismatch: expected {expected_digest}, got {digest}")
    }
    fs::rename(&partial, destination).context("atomically install downloaded model")?;
    fs::write(
        destination.with_added_extension("sha256"),
        format!("{digest}\n"),
    )?;
    Ok(destination.to_path_buf())
}

/// A model is usable only when its recorded digest matches the actual file.
pub fn verify_installed_model(name: &str) -> Result<PathBuf> {
    model_url(name)?;
    let path = model_path(name);
    verify_model_path(&path, minimum_model_size(name))?;
    Ok(path)
}

fn verify_model_path(path: &Path, minimum_size: u64) -> Result<()> {
    if fs::metadata(path)?.len() < minimum_size {
        bail!("model file is unexpectedly small")
    }
    let checksum_path = path.with_added_extension("sha256");
    let expected = fs::read_to_string(&checksum_path)
        .with_context(|| {
            format!(
                "missing model checksum at {}; use Repair in Settings",
                checksum_path.display()
            )
        })?
        .trim()
        .to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!(
            "invalid model checksum at {}; use Repair in Settings",
            checksum_path.display()
        )
    }
    if parakeet_by_path(path).is_some_and(|p| expected != p.sha256)
        || sha256_file(path)? != expected
    {
        bail!("installed model checksum mismatch; use Repair in Settings")
    }
    Ok(())
}

fn remote_sha256(url: &str) -> Result<String> {
    let output = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--head",
            "--connect-timeout",
            "15",
            "--max-time",
            "60",
            url,
        ])
        .output()
        .context("request model metadata")?;
    if !output.status.success() {
        bail!("could not retrieve model checksum")
    }
    let headers = String::from_utf8_lossy(&output.stdout);
    headers
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("x-linked-etag") {
                let digest = value.trim().trim_matches('"');
                (digest.len() == 64 && digest.chars().all(|c| c.is_ascii_hexdigit()))
                    .then(|| digest.to_ascii_lowercase())
            } else {
                None
            }
        })
        .next()
        .context("model host did not provide a SHA-256 checksum")
}

/// Deletes an installed model and its checksum file. Refuses names that are
/// not known profiles so a stray value cannot delete anything else.
pub fn remove_model(name: &str) -> Result<()> {
    let name = canonical_model_name(name);
    if !MODEL_PROFILES.iter().any(|profile| profile.name == name)
        && !UNLISTED_MODELS.contains(&name)
        && name != VAD_MODEL
    {
        bail!("unknown model name: {name}")
    }
    let path = model_path(name);
    if !path.is_file() {
        bail!("model '{name}' is not installed")
    }
    fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
    let _ = fs::remove_file(path.with_added_extension("sha256"));
    Ok(())
}

/// Size on disk of an installed model, if present.
pub fn installed_model_size(name: &str) -> Option<u64> {
    fs::metadata(model_path(name)).ok().map(|meta| meta.len())
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}

/// Languages offered in Settings, as Whisper codes and display names.
pub const LANGUAGES: [(&str, &str); 20] = [
    ("en", "English"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
    ("nl", "Dutch"),
    ("sv", "Swedish"),
    ("pl", "Polish"),
    ("uk", "Ukrainian"),
    ("ru", "Russian"),
    ("tr", "Turkish"),
    ("ar", "Arabic"),
    ("hi", "Hindi"),
    ("bn", "Bengali"),
    ("ta", "Tamil"),
    ("zh", "Chinese"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("id", "Indonesian"),
];

/// One transcription request. The optional fields select a byte range of the
/// capture file; when absent the whole file is transcribed. Absent fields keep
/// new apps compatible with old workers and vice versa.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerRequest {
    pub id: u64,
    pub audio_path: PathBuf,
    pub language: Option<String>,
    /// 0-based chunk index within the session, echoed back in the response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk: Option<u32>,
    /// Byte offset into `audio_path`; must be even (16-bit samples).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_length: Option<u64>,
    /// Text recognised so far in this session, used to keep casing and
    /// punctuation consistent across chunk boundaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_prompt: Option<String>,
    /// Legacy flag accepted for protocol compatibility; workers ignore it.
    #[serde(default)]
    pub clean_style_bias: bool,
    /// User terms placed in the recognition prompt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vocabulary: Vec<String>,
    /// Opt-in window title and highlighted text, placed after the vocabulary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_context: Option<String>,
}

impl WorkerRequest {
    pub fn whole_file(id: u64, audio_path: PathBuf, language: Option<String>) -> Self {
        Self {
            id,
            audio_path,
            language,
            chunk: None,
            byte_offset: None,
            byte_length: None,
            initial_prompt: None,
            clean_style_bias: false,
            vocabulary: Vec::new(),
            screen_context: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerResponse {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk: Option<u32>,
    pub ok: bool,
    pub text: String,
    pub error: Option<String>,
}

pub struct WorkerClient {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    backend: String,
}

/// Two minutes plus the audio's own length: one request covers a whole take
/// when "Transcribe while recording" is off, up to 30 minutes.
fn transcribe_timeout(request: &WorkerRequest) -> Duration {
    let bytes = request
        .byte_length
        .or_else(|| fs::metadata(&request.audio_path).ok().map(|m| m.len()))
        .unwrap_or(0);
    // 16 kHz mono s16le is 32 bytes per millisecond.
    Duration::from_secs(120) + Duration::from_millis(bytes / 32)
}

/// How long a cancelled request may still run before its worker is stopped:
/// about what hashing and loading a model again costs.
pub const CANCEL_GRACE: Duration = Duration::from_secs(3);

impl WorkerClient {
    pub fn spawn(worker: &Path, model: &Path) -> Result<Self> {
        let mut command = Command::new(worker);
        // transcribe.cpp's tensor dumps include audio features and are
        // independent of both its log settings and Mumbl's snippet preference.
        command.env_remove("TRANSCRIBE_DUMP_DIR");
        if worker
            .file_name()
            .is_some_and(|name| name == worker_names(model).1)
        {
            let existing = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
            let cuda_paths = [
                "/usr/local/cuda/targets/x86_64-linux/lib",
                "/usr/local/cuda/lib64",
                "/usr/local/cuda-13.1/targets/x86_64-linux/lib",
                "/usr/local/cuda-13/targets/x86_64-linux/lib",
            ];
            let mut paths = mumbl_platform::model_dir()
                .parent()
                .map(|dir| dir.join("cuda/lib").to_string_lossy().into_owned())
                .unwrap_or_default();
            if !paths.is_empty() {
                paths.push(':');
            }
            paths.push_str(&cuda_paths.join(":"));
            if !existing.is_empty() {
                paths.push(':');
                paths.push_str(&existing);
            }
            command.env("LD_LIBRARY_PATH", paths);
        }
        let mut child = command
            .arg("--model")
            .arg(model)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("start inference worker at {}", worker.display()))?;
        let stdin = child.stdin.take().context("worker stdin missing")?;
        let stdout = child.stdout.take().context("worker stdout missing")?;
        let mut client = Self {
            child,
            stdin,
            stdout,
            backend: String::new(),
        };
        let ready = client
            .read_response(Duration::from_secs(60))
            .context("wait for inference worker startup")?;
        if ready.id != 0 || !ready.ok || !ready.text.starts_with("ready:") {
            bail!("inference worker did not complete its startup handshake")
        }
        client.backend = ready.text.trim_start_matches("ready:").to_owned();
        Ok(client)
    }

    pub fn backend(&self) -> &str {
        &self.backend
    }

    /// False once a failed or hung request has stopped the worker.
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn spawn_preferred(model: &Path, device: ComputeDevice) -> Result<Self> {
        verify_model_path(model, 500_000)?;
        Self::spawn_from_candidates(model, sibling_workers_for(model, device)?, false)
    }

    pub fn spawn_for_retry(model: &Path, device: ComputeDevice) -> Result<Self> {
        verify_model_path(model, 500_000)?;
        Self::spawn_from_candidates(model, sibling_workers_for(model, device)?, true)
    }

    fn spawn_from_candidates(model: &Path, mut workers: Vec<PathBuf>, retry: bool) -> Result<Self> {
        // The GPU can pass a short warm-up but fail a longer request. Only
        // auto mode offers both workers. Honour an explicit backend choice.
        if retry {
            workers.reverse();
        }
        let mut failures = Vec::new();
        for worker in workers {
            match Self::spawn(&worker, model) {
                Ok(client) => return Ok(client),
                Err(error) => failures.push(format!("{}: {error:#}", worker.display())),
            }
        }
        bail!("no inference backend could start: {}", failures.join("; "))
    }

    pub fn transcribe(&mut self, request: &WorkerRequest) -> Result<String> {
        self.transcribe_checked(request, || true)
    }

    pub fn transcribe_checked(
        &mut self,
        request: &WorkerRequest,
        is_current: impl Fn() -> bool,
    ) -> Result<String> {
        // Cancelled while the worker started: there is nothing to wait for.
        if !is_current() {
            bail!("inference request was cancelled")
        }
        serde_json::to_writer(&mut self.stdin, request)?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()?;
        let response = self.read_response_checked(transcribe_timeout(request), is_current)?;
        if response.id != request.id || response.chunk != request.chunk {
            bail!("inference worker returned a mismatched session")
        }
        if response.ok {
            Ok(response.text)
        } else {
            bail!(response.error.unwrap_or_else(|| "inference failed".into()))
        }
    }

    fn read_response(&mut self, timeout: Duration) -> Result<WorkerResponse> {
        self.read_response_checked(timeout, || true)
    }

    fn read_response_checked(
        &mut self,
        timeout: Duration,
        is_current: impl Fn() -> bool,
    ) -> Result<WorkerResponse> {
        let result = read_response_line(&mut self.stdout, timeout, is_current);
        if result.is_err() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let line = result?.context("inference request was cancelled")?;
        serde_json::from_str(&line).context("invalid inference worker response")
    }
}

/// The worker's next line, or `None` if its request was cancelled meanwhile.
/// Starting a worker again reloads the model, so a cancelled request may
/// finish, unless that takes too long.
fn read_response_line(
    reader: &mut impl ReadAndFd,
    timeout: Duration,
    is_current: impl Fn() -> bool,
) -> Result<Option<String>> {
    let mut deadline = Instant::now() + timeout;
    let mut cancelled = false;
    let mut line = Vec::new();
    loop {
        if !cancelled && !is_current() {
            cancelled = true;
            deadline = deadline.min(Instant::now() + CANCEL_GRACE);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if cancelled {
                bail!("inference request was cancelled")
            }
            bail!(
                "inference worker timed out after {} seconds",
                timeout.as_secs()
            )
        }
        let mut descriptor = libc::pollfd {
            fd: reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout_ms = remaining.as_millis().clamp(1, 100) as i32;
        let ready = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
        if ready == 0 {
            continue;
        }
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error).context("wait for inference worker");
        }
        let mut byte = [0_u8; 1];
        if reader.read(&mut byte)? == 0 {
            bail!("inference worker exited")
        }
        line.push(byte[0]);
        if line.len() > 1024 * 1024 {
            bail!("inference worker response exceeded 1 MiB")
        }
        if byte[0] == b'\n' {
            if cancelled {
                return Ok(None);
            }
            return String::from_utf8(line)
                .map(Some)
                .context("inference worker response was not UTF-8");
        }
    }
}

trait ReadAndFd: Read + AsRawFd {}
impl<T: Read + AsRawFd> ReadAndFd for T {}

impl Drop for WorkerClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn sibling_worker() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let candidate = exe
        .parent()
        .context("executable has no parent")?
        .join("mumbl-whisper-worker");
    if candidate.is_file() {
        Ok(candidate)
    } else {
        bail!("mumbl-whisper-worker was not found beside the application")
    }
}

fn worker_names(model: &Path) -> (&'static str, &'static str) {
    if is_parakeet_file(model) {
        ("mumbl-parakeet-worker", "mumbl-parakeet-worker-gpu")
    } else {
        ("mumbl-whisper-worker", "mumbl-whisper-worker-gpu")
    }
}

/// Whether the GPU worker for `model` ships beside the application.
/// Release builds without GPU support leave it out.
pub fn gpu_worker_installed(model: &Path) -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(worker_names(model).1)))
        .is_some_and(|gpu| gpu.is_file())
}

/// `MUMBL_ASR_BACKEND`, when set, wins over the Compute setting.
fn backend_name(env: Option<&str>, device: ComputeDevice) -> &str {
    env.unwrap_or(device.backend())
}

fn sibling_workers_for(model: &Path, device: ComputeDevice) -> Result<Vec<PathBuf>> {
    let exe = std::env::current_exe()?;
    let directory = exe.parent().context("executable has no parent")?;
    let (cpu, gpu) = worker_names(model);
    let env = std::env::var("MUMBL_ASR_BACKEND").ok();
    workers_for_backend(
        backend_name(env.as_deref(), device),
        directory.join(cpu),
        directory.join(gpu),
        |gpu| gpu.is_file() && nvidia_gpu_listed(Path::new("nvidia-smi"), NVIDIA_SMI_TIMEOUT),
    )
}

/// Long enough for a cold driver load; a wedged driver hangs `nvidia-smi` forever.
// shortcut: each worker start probes again, so a driver that stays wedged
// leaves one unkillable nvidia-smi per start; remember a timeout if that's seen.
const NVIDIA_SMI_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether `nvidia-smi -L` succeeds within `timeout`; a hung one is killed.
fn nvidia_gpu_listed(program: &Path, timeout: Duration) -> bool {
    let mut command = Command::new(program);
    command.arg("-L");
    mumbl_platform::bounded_status(command, timeout).unwrap_or(false)
}

/// Workers to try in order for a backend name (`MUMBL_ASR_BACKEND` or config).
fn workers_for_backend(
    backend: &str,
    cpu: PathBuf,
    gpu: PathBuf,
    gpu_available: impl FnOnce(&Path) -> bool,
) -> Result<Vec<PathBuf>> {
    match backend {
        "cpu" => Ok(vec![cpu]),
        "gpu" | "cuda" | "vulkan" => Ok(vec![gpu]),
        "auto" if gpu_available(&gpu) => Ok(vec![gpu, cpu]),
        "auto" => Ok(vec![cpu]),
        value => {
            bail!("invalid MUMBL_ASR_BACKEND '{value}'; expected auto, gpu, cuda, vulkan, or cpu")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_hung_nvidia_smi_is_killed_instead_of_blocking_worker_selection() {
        let dir = tempfile::tempdir().unwrap();
        let fake = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let started = std::time::Instant::now();
        let hung = fake("hung", "exec sleep 1000");
        assert!(!nvidia_gpu_listed(&hung, Duration::from_millis(300)));
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(nvidia_gpu_listed(
            &fake("ok", "[ \"$1\" = -L ]"),
            NVIDIA_SMI_TIMEOUT
        ));
        assert!(!nvidia_gpu_listed(
            &fake("fails", "exit 9"),
            NVIDIA_SMI_TIMEOUT
        ));
        assert!(!nvidia_gpu_listed(
            &dir.path().join("absent"),
            NVIDIA_SMI_TIMEOUT
        ));
    }

    #[test]
    fn the_compute_setting_picks_workers_unless_the_environment_overrides_it() {
        let pick = |backend, gpu| {
            workers_for_backend(backend, "cpu".into(), "gpu".into(), |_| gpu).map(|workers| {
                workers
                    .iter()
                    .map(|w| w.display().to_string())
                    .collect::<Vec<_>>()
            })
        };
        // The setting alone.
        assert_eq!(pick(ComputeDevice::Cpu.backend(), true).unwrap(), ["cpu"]);
        assert_eq!(pick(ComputeDevice::Gpu.backend(), false).unwrap(), ["gpu"]);
        assert_eq!(
            pick(ComputeDevice::Auto.backend(), true).unwrap(),
            ["gpu", "cpu"]
        );
        assert_eq!(pick(ComputeDevice::Auto.backend(), false).unwrap(), ["cpu"]);
        // The environment wins, even when it asks for auto.
        assert_eq!(backend_name(Some("auto"), ComputeDevice::Cpu), "auto");
        assert_eq!(backend_name(Some("vulkan"), ComputeDevice::Cpu), "vulkan");
        assert_eq!(backend_name(None, ComputeDevice::Gpu), "gpu");
        assert_eq!(pick("vulkan", false).unwrap(), ["gpu"]);
        assert!(pick("tpu", true).is_err());
    }

    #[test]
    fn a_whole_long_take_gets_its_audio_length_on_top_of_two_minutes() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("capture.raw");
        let request = WorkerRequest::whole_file(1, raw.clone(), None);
        assert_eq!(transcribe_timeout(&request), Duration::from_secs(120));
        // A sparse 30-minute capture, sent whole as with streaming off.
        fs::File::create(&raw)
            .unwrap()
            .set_len(mumbl_core::MAX_RECORDING_SECONDS * 32_000)
            .unwrap();
        assert_eq!(
            transcribe_timeout(&request),
            Duration::from_secs(120 + mumbl_core::MAX_RECORDING_SECONDS)
        );
    }

    fn model_server(body: Vec<u8>, digest: String) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model.bin", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0_u8; 2048];
                let count = stream.read(&mut request).unwrap();
                let head = request[..count].starts_with(b"HEAD ");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nx-linked-etag: \"{digest}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
                if !head {
                    stream.write_all(&body).unwrap();
                }
            }
        });
        (url, handle)
    }

    /// Answers one request with `response`, or just exits when it is empty.
    fn fake_worker(path: &Path, response: &str) {
        fake_worker_script(
            path,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' '{{\"id\":0,\"ok\":true,\"text\":\"ready:test\",\"error\":null}}'\nIFS= read -r request\n[ -z '{response}' ] || printf '%s\\n' '{response}'\n"
            ),
        );
    }

    fn fake_worker_script(path: &Path, script: &str) {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        // A test forking in parallel can briefly hold the new script open
        // (ETXTBSY, see #28). Once it runs, no later start can hit that.
        for _ in 0..50 {
            let mut probe = Command::new(path);
            match probe.stdin(Stdio::null()).stdout(Stdio::null()).status() {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                result => {
                    result.unwrap();
                    return;
                }
            }
        }
        panic!("{} stayed busy", path.display());
    }

    #[test]
    fn only_known_model_names_are_allowed() {
        assert!(model_url("tiny.en").is_ok());
        assert!(model_url("large-v3-turbo").is_ok());
        assert!(model_url("large-v3-turbo-q5_0").is_ok());
        assert!(model_url("large-v3").is_ok());
        assert!(model_url("medium.en").is_ok());
        assert!(model_url("large-v2").is_err());
        assert!(model_url("silero-vad").unwrap().contains("whisper-vad"));
        assert!(model_url("../../secret").is_err());
    }

    #[test]
    fn parakeet_uses_its_own_worker_and_pinned_english_model() {
        let path = model_path("parakeet");
        assert_eq!(path, model_path(PARAKEET_MODEL));
        assert!(path.ends_with("parakeet-unified-en-0.6b-Q8_0.gguf"));
        let url = model_url(PARAKEET_MODEL).unwrap();
        assert!(url.ends_with(
            "/parakeet-unified-en-0.6b-gguf/resolve/7e948f21b7bdbac698d3318db9d350f1096f3b6c/parakeet-unified-en-0.6b-Q8_0.gguf"
        ));
        assert!(english_only("parakeet") && english_only(PARAKEET_MODEL));
        assert!(english_only("tiny.en") && !english_only(WHISPER_TURBO_Q5));
        assert_eq!(
            worker_names(&path),
            ("mumbl-parakeet-worker", "mumbl-parakeet-worker-gpu")
        );
        assert_eq!(
            worker_names(&model_path(WHISPER_TURBO_Q5)),
            ("mumbl-whisper-worker", "mumbl-whisper-worker-gpu")
        );
        assert_eq!(
            model_path(WHISPER_TURBO_Q5).with_added_extension("sha256"),
            model_path(WHISPER_TURBO_Q5).with_extension("bin.sha256")
        );
    }

    #[test]
    fn multilingual_parakeet_models_are_pinned_and_use_the_parakeet_worker() {
        for (name, repo, file) in [
            (
                PARAKEET_V3_MODEL,
                "handy-computer/parakeet-tdt-0.6b-v3-gguf/resolve/d8d8c32cb2017c57e5307767343e97870f8a7f53/",
                "parakeet-tdt-0.6b-v3-Q8_0.gguf",
            ),
            (
                PARAKEET_ULTRA_MODEL,
                "handy-computer/parakeet-ultra-gguf/resolve/a1539be1b849ea7463b88343e5277b373d0c4ea9/",
                "parakeet-ultra-Q8_0.gguf",
            ),
        ] {
            let path = model_path(name);
            assert!(path.ends_with(file));
            assert_eq!(
                model_url(name).unwrap(),
                format!("https://huggingface.co/{repo}{file}")
            );
            assert!(is_parakeet(name) && !english_only(name));
            assert_eq!(parakeet_by_path(&path).unwrap().sha256.len(), 64);
            assert_eq!(
                worker_names(&path),
                ("mumbl-parakeet-worker", "mumbl-parakeet-worker-gpu")
            );
            assert!(MODEL_PROFILES.iter().any(|p| p.name == name));
        }
        assert!(is_parakeet("parakeet") && !is_parakeet(WHISPER_TURBO_Q5));
        // A file named like a Parakeet model elsewhere is still pinned by name.
        assert!(!is_parakeet_file(Path::new(
            "/models/ggml-parakeet-ultra.bin"
        )));
    }

    #[test]
    fn parakeet_rejects_a_different_model_even_with_a_matching_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("parakeet-ultra-Q8_0.gguf");
        fs::write(&model, b"wrong model").unwrap();
        fs::write(
            model.with_added_extension("sha256"),
            sha256_file(&model).unwrap(),
        )
        .unwrap();
        assert!(verify_model_path(&model, 1).is_err());
        let source = dir.path().join("download");
        fs::write(&source, b"corrupt model").unwrap();
        let url = format!("file://{}", source.display());
        let error = download_verified_model(&url, &model, 1).unwrap_err();
        assert!(error.to_string().contains("checksum mismatch"));
        assert_eq!(fs::read(&model).unwrap(), b"wrong model");
        assert!(!model.with_added_extension("partial").exists());
    }

    #[test]
    fn exactly_one_profile_is_recommended_and_listed_first() {
        assert_eq!(MODEL_PROFILES.iter().filter(|p| p.recommended).count(), 1);
        assert!(MODEL_PROFILES[0].recommended);
        assert_eq!(MODEL_PROFILES[0].name, PARAKEET_MODEL);
    }

    #[test]
    fn remove_model_rejects_unknown_names() {
        assert!(remove_model("../../etc/passwd").is_err());
    }

    #[test]
    fn requests_without_ranges_stay_compatible() {
        let request = WorkerRequest::whole_file(3, PathBuf::from("/tmp/a.raw"), None);
        let json = serde_json::to_string(&request).unwrap();
        assert!(!json.contains("byte_offset"));
        let legacy: WorkerRequest =
            serde_json::from_str(r#"{"id":3,"audio_path":"/tmp/a.raw","language":null}"#).unwrap();
        assert_eq!(legacy.chunk, None);
        assert!(!legacy.clean_style_bias);
        assert!(!request.clean_style_bias);
        let legacy: WorkerResponse =
            serde_json::from_str(r#"{"id":3,"ok":true,"text":"hi","error":null}"#).unwrap();
        assert_eq!(legacy.chunk, None);
    }

    #[test]
    fn installed_model_requires_matching_checksum() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("ggml-test.bin");
        fs::write(&model, [1_u8, 2, 3, 4]).unwrap();
        assert!(verify_model_path(&model, 4).is_err());
        fs::write(
            model.with_extension("bin.sha256"),
            sha256_file(&model).unwrap(),
        )
        .unwrap();
        assert!(verify_model_path(&model, 4).is_ok());
        fs::write(&model, [1_u8, 2, 3, 5]).unwrap();
        assert!(verify_model_path(&model, 4).is_err());
    }

    #[test]
    fn local_download_installs_only_matching_model_bytes() {
        let body = b"test model bytes".to_vec();
        let digest = hex::encode(Sha256::digest(&body));
        let dir = tempfile::tempdir().unwrap();
        let good_path = dir.path().join("good.bin");
        let (url, server) = model_server(body.clone(), digest.clone());
        assert_eq!(
            download_verified_model(&url, &good_path, 4).unwrap(),
            good_path
        );
        server.join().unwrap();
        assert_eq!(fs::read(&good_path).unwrap(), body);
        assert_eq!(
            fs::read_to_string(good_path.with_extension("bin.sha256"))
                .unwrap()
                .trim(),
            digest
        );

        let bad_path = dir.path().join("bad.bin");
        let (url, server) = model_server(body, "0".repeat(64));
        let error = download_verified_model(&url, &bad_path, 4).unwrap_err();
        server.join().unwrap();
        assert!(error.to_string().contains("checksum mismatch"));
        assert!(!bad_path.exists());
        assert!(!bad_path.with_extension("bin.partial").exists());
    }

    #[test]
    fn worker_ipc_rejects_mismatched_and_failed_responses() {
        let dir = tempfile::tempdir().unwrap();
        let worker = dir.path().join("fake-worker");
        let model = dir.path().join("unused-model");
        let mut request = WorkerRequest::whole_file(7, dir.path().join("audio.raw"), None);
        request.chunk = Some(2);

        fake_worker(
            &worker,
            r#"{"id":7,"chunk":2,"ok":true,"text":"hello","error":null}"#,
        );
        let mut client = WorkerClient::spawn(&worker, &model).unwrap();
        assert_eq!(client.backend(), "test");
        assert_eq!(client.transcribe(&request).unwrap(), "hello");
        drop(client);

        fake_worker(
            &worker,
            r#"{"id":8,"chunk":2,"ok":true,"text":"wrong","error":null}"#,
        );
        let mut client = WorkerClient::spawn(&worker, &model).unwrap();
        assert!(
            client
                .transcribe(&request)
                .unwrap_err()
                .to_string()
                .contains("mismatched")
        );
        drop(client);

        fake_worker(
            &worker,
            r#"{"id":7,"chunk":2,"ok":false,"text":"","error":"model failed"}"#,
        );
        let mut client = WorkerClient::spawn(&worker, &model).unwrap();
        assert!(
            client
                .transcribe(&request)
                .unwrap_err()
                .to_string()
                .contains("model failed")
        );
    }

    #[test]
    fn failed_accelerator_worker_falls_back_to_cpu_worker() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = dir.path().join("mumbl-whisper-worker-gpu");
        let cpu = dir.path().join("mumbl-whisper-worker");
        fs::write(
            &gpu,
            "#!/bin/sh\nprintf '%s\\n' '{\"id\":0,\"ok\":false,\"text\":\"\",\"error\":\"GPU unavailable\"}'\n",
        )
        .unwrap();
        fs::set_permissions(&gpu, fs::Permissions::from_mode(0o700)).unwrap();
        fake_worker(&cpu, r#"{"id":1,"ok":true,"text":"ok","error":null}"#);
        let model = dir.path().join("unused-model");
        let client = WorkerClient::spawn_from_candidates(&model, vec![gpu, cpu], false).unwrap();
        assert_eq!(client.backend(), "test");
    }

    #[test]
    fn auto_retries_on_cpu_when_the_gpu_worker_fails_after_startup() {
        for (model, reply) in [
            // An error reply, then a worker that dies reading its first request.
            (
                PARAKEET_MODEL,
                r#"{"id":1,"chunk":2,"ok":false,"text":"","error":"kernel failed"}"#,
            ),
            (PARAKEET_MODEL, ""),
            (WHISPER_TURBO_Q5, ""),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let model = dir.path().join(model_path(model).file_name().unwrap());
            let (cpu, gpu) = worker_names(&model);
            let (cpu, gpu) = (dir.path().join(cpu), dir.path().join(gpu));
            fake_worker(&gpu, reply);
            // Answers only for the same session and chunk.
            fake_worker(
                &cpu,
                r#"{"id":1,"chunk":2,"ok":true,"text":"recovered","error":null}"#,
            );
            let mut request = WorkerRequest::whole_file(1, dir.path().join("audio.raw"), None);
            request.chunk = Some(2);
            let run = |backend, retry| {
                let workers =
                    workers_for_backend(backend, cpu.clone(), gpu.clone(), |_| true).unwrap();
                WorkerClient::spawn_from_candidates(&model, workers, retry)
                    .unwrap()
                    .transcribe(&request)
            };
            assert!(run("auto", false).is_err());
            assert_eq!(run("auto", true).unwrap(), "recovered");
            // A forced GPU never moves to the CPU.
            assert!(run("gpu", true).is_err());
        }
    }

    #[test]
    fn a_cancelled_request_leaves_the_warm_worker_ready_for_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let worker = dir.path().join("fake-worker");
        let received = dir.path().join("received");
        // Like `serve`: one answer per request, in order, tagged with its id.
        let script = r#"#!/bin/sh
echo '{"id":0,"ok":true,"text":"ready:test","error":null}'
IFS= read -r request
: >'RECEIVED'
echo '{"id":1,"ok":true,"text":"cancelled words","error":null}'
IFS= read -r request
echo '{"id":3,"ok":true,"text":"next words","error":null}'
"#;
        fake_worker_script(
            &worker,
            &script.replace("RECEIVED", &received.to_string_lossy()),
        );
        // Written by the probe run that waits out ETXTBSY.
        fs::remove_file(&received).unwrap();
        let mut client = WorkerClient::spawn(&worker, &dir.path().join("unused-model")).unwrap();

        let mut request = WorkerRequest::whole_file(1, dir.path().join("audio.raw"), None);
        let error = client.transcribe_checked(&request, || !received.exists());
        assert!(error.unwrap_err().to_string().contains("cancelled"));
        assert!(client.is_running());
        // Cancelled before it was sent, so the worker never answers it.
        request.id = 2;
        assert!(client.transcribe_checked(&request, || false).is_err());

        request.id = 3;
        assert_eq!(client.transcribe(&request).unwrap(), "next words");
    }

    #[test]
    fn partial_worker_line_respects_deadline() {
        use std::os::unix::net::UnixStream;
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(b"{\"id\":1").unwrap();
        let error =
            read_response_line(&mut reader, Duration::from_millis(40), || true).unwrap_err();
        assert!(error.to_string().contains("timed out"));
        assert!(
            read_response_line(&mut reader, Duration::from_secs(1), || false)
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );
    }
}
