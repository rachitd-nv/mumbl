#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
manifest="$project_dir/Cargo.toml"
target_dir="${CARGO_TARGET_DIR:-$project_dir/target}"
release_dir="$target_dir/release"
accelerated_target="$target_dir/accelerated"

cargo build --locked --release --workspace --manifest-path "$manifest" --target-dir "$target_dir"

# An upgrade must not leave a GPU worker from an earlier build installed.
rm -f -- "$release_dir/mumbl-whisper-worker-gpu" "$release_dir/mumbl-parakeet-worker-gpu"

build_accelerated_workers() {
    local backend="$1" worker
    # A missing native dependency for one engine must not disable the other.
    for worker in mumbl-whisper-worker mumbl-parakeet-worker; do
        if cargo build --locked --release --target-dir "$accelerated_target" \
            --package "$worker" --features "$backend" --manifest-path "$manifest"; then
            cp -- "$accelerated_target/release/$worker" "$release_dir/$worker-gpu"
        else
            printf '%s build of %s unavailable; using its CPU worker.\n' "$backend" "$worker" >&2
        fi
    done
}

cuda_include="/usr/local/cuda/targets/x86_64-linux/include"
cuda_lib="/usr/local/cuda/targets/x86_64-linux/lib"
local_cuda="${XDG_DATA_HOME:-$HOME/.local/share}/mumbl/cuda"
if [ ! -f "$cuda_include/cublas_v2.h" ] && [ -f "$local_cuda/include/cublas_v2.h" ]; then
    cuda_include="$local_cuda/include"
    cuda_lib="$local_cuda/lib"
fi

if command -v nvidia-smi >/dev/null 2>&1 && [ -x /usr/local/cuda/bin/nvcc ] && [ -f "$cuda_include/cublas_v2.h" ]; then
    cuda_arch="$(nvidia-smi --query-gpu=compute_cap --format=csv,noheader 2>/dev/null | head -1 | tr -d '.[:space:]' || true)"
    if [ -n "$cuda_arch" ]; then
        PATH="/usr/local/cuda/bin:$PATH" \
        CPATH="$cuda_include${CPATH:+:$CPATH}" \
        LIBRARY_PATH="$cuda_lib${LIBRARY_PATH:+:$LIBRARY_PATH}" \
        LD_LIBRARY_PATH="$cuda_lib:/usr/local/cuda/targets/x86_64-linux/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
        CMAKE_INCLUDE_PATH="$cuda_include" CMAKE_LIBRARY_PATH="$cuda_lib" \
        CMAKE_CUDA_ARCHITECTURES="$cuda_arch" \
        TRANSCRIBE_CMAKE_ARGS="${TRANSCRIBE_CMAKE_ARGS:+$TRANSCRIBE_CMAKE_ARGS }-DCMAKE_CUDA_ARCHITECTURES=$cuda_arch" \
        build_accelerated_workers cuda
    fi
elif [ -f /usr/include/vulkan/vulkan_core.h ] && [ "0$(sed -n 's/^#define VK_HEADER_VERSION \([0-9][0-9]*\)$/\1/p' /usr/include/vulkan/vulkan_core.h | head -1)" -ge 280 ]; then
    build_accelerated_workers vulkan
fi
