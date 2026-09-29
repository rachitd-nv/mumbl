#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
worker="$project_dir/target/release/mumbl-whisper-worker"
model="${XDG_DATA_HOME:-$HOME/.local/share}/mumbl/models/ggml-large-v3-turbo-q5_0.bin"
test -x "$worker" || { printf 'Build the release worker first.\n' >&2; exit 1; }
test -f "$model" || { printf 'Install the default model first.\n' >&2; exit 1; }
command -v espeak >/dev/null || { printf 'espeak is required for this optional smoke test.\n' >&2; exit 1; }
command -v python3 >/dev/null || { printf 'python3 is required for this optional smoke test.\n' >&2; exit 1; }

scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT
espeak -s 145 -w "$scratch/speech.wav" 'Hello from Mumbl. This is an offline transcription test.'

python3 - "$worker" "$model" "$scratch/speech.wav" "$scratch/speech.raw" <<'PY'
import array
import json
import subprocess
import sys
import wave

worker, model, wav_path, raw_path = sys.argv[1:]
with wave.open(wav_path, "rb") as wav:
    assert wav.getsampwidth() == 2
    rate = wav.getframerate()
    channels = wav.getnchannels()
    samples = array.array("h", wav.readframes(wav.getnframes()))
if sys.byteorder != "little":
    samples.byteswap()
mono = [sum(samples[i:i + channels]) / channels for i in range(0, len(samples), channels)]
resampled = array.array("h")
for i in range(int(len(mono) * 16000 / rate)):
    position = i * rate / 16000
    lower = int(position)
    upper = min(lower + 1, len(mono) - 1)
    fraction = position - lower
    resampled.append(int(mono[lower] * (1 - fraction) + mono[upper] * fraction))
with open(raw_path, "wb") as raw:
    raw.write(resampled.tobytes())

request = {"id": 1, "audio_path": raw_path, "language": "en", "chunk": 0}
run = subprocess.run(
    [worker, "--model", model],
    input=json.dumps(request) + "\n",
    text=True,
    capture_output=True,
    timeout=120,
    check=True,
)
messages = [json.loads(line) for line in run.stdout.splitlines()]
assert len(messages) == 2, messages
assert messages[0]["id"] == 0 and messages[0]["text"].startswith("ready:"), messages
assert messages[1]["id"] == 1 and messages[1]["chunk"] == 0, messages
assert messages[1]["ok"] and messages[1]["text"].strip(), messages
print("Real worker transcription verified:", messages[1]["text"].strip())
PY
