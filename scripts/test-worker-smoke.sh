#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
case "${1:-parakeet}" in
    whisper) engine=whisper; file=ggml-large-v3-turbo-q5_0.bin ;;
    parakeet) engine=parakeet; file=parakeet-unified-en-0.6b-Q8_0.gguf ;;
    *) printf 'Usage: %s [whisper|parakeet]\n' "$0" >&2; exit 1 ;;
esac
worker="${CARGO_TARGET_DIR:-$project_dir/target}/release/mumbl-$engine-worker"
model="${XDG_DATA_HOME:-$HOME/.local/share}/mumbl/models/$file"
test -x "$worker" || { printf 'Build the release worker first.\n' >&2; exit 1; }
test -f "$model" || { printf 'Install %s first.\n' "$file" >&2; exit 1; }
command -v espeak >/dev/null || { printf 'espeak is required for this optional smoke test.\n' >&2; exit 1; }
command -v python3 >/dev/null || { printf 'python3 is required for this optional smoke test.\n' >&2; exit 1; }

scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT
espeak -s 145 -w "$scratch/speech.wav" 'Hello from Mumbl. This is an offline transcription test.'

python3 - "$worker" "$model" "$scratch/speech.wav" "$scratch/speech.raw" <<'PY'
import array
import json
import random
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
requests = [request]
if "parakeet" in worker.rsplit("/", 1)[-1]:
    # The pinned tokenizer rejects this reserved term. Dictation must survive.
    request["vocabulary"] = ["<blank>"]
    rng = random.Random(0)
    with open(raw_path, "ab") as raw:
        raw.write(array.array("h", [rng.randint(-35, 35) for _ in range(16000)]).tobytes())
    request["byte_length"] = len(resampled) * 2
    for i, length in enumerate([16000, 32000], start=1):
        requests.append(dict(id=2, chunk=i, language="en", audio_path=raw_path,
                             byte_offset=len(resampled) * 2, byte_length=length))
run = subprocess.run(
    [worker, "--model", model],
    input="".join(json.dumps(item) + "\n" for item in requests),
    text=True,
    capture_output=True,
    timeout=120,
    check=True,
)
messages = [json.loads(line) for line in run.stdout.splitlines()]
assert len(messages) == len(requests) + 1, messages
assert messages[0]["id"] == 0 and messages[0]["text"].startswith("ready:"), messages
assert messages[1]["id"] == 1 and messages[1]["chunk"] == 0, messages
assert messages[1]["ok"] and messages[1]["text"].strip(), messages
for i, message in enumerate(messages[2:], start=1):
    assert message["id"] == 2 and message["chunk"] == i, message
    assert message["ok"] and not message["text"].strip(), message
print("Real worker transcription verified:", messages[1]["text"].strip())
PY
