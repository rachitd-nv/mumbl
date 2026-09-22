#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
applications_dir="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
icons_dir="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps"
autostart_dir="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"

cargo build --release --workspace --manifest-path "$project_dir/Cargo.toml"
accelerated_target="$project_dir/target/accelerated"
if command -v nvidia-smi >/dev/null 2>&1 && [ -f /usr/local/cuda/include/cublas_v2.h ]; then
    cuda_arch="$(nvidia-smi --query-gpu=compute_cap --format=csv,noheader | head -1 | tr -d '.')"
    PATH="/usr/local/cuda/bin:$PATH" CMAKE_CUDA_ARCHITECTURES="$cuda_arch" CARGO_TARGET_DIR="$accelerated_target" cargo build --release --package flow-whisper-worker --features cuda --manifest-path "$project_dir/Cargo.toml"
    cp "$accelerated_target/release/flow-whisper-worker" "$project_dir/target/release/flow-whisper-worker-gpu"
elif [ -f /usr/include/vulkan/vulkan_core.h ] && [ "0$(sed -n 's/^#define VK_HEADER_VERSION \([0-9][0-9]*\)$/\1/p' /usr/include/vulkan/vulkan_core.h | head -1)" -ge 280 ]; then
    if CARGO_TARGET_DIR="$accelerated_target" cargo build --release --package flow-whisper-worker --features vulkan --manifest-path "$project_dir/Cargo.toml"; then
        cp "$accelerated_target/release/flow-whisper-worker" "$project_dir/target/release/flow-whisper-worker-gpu"
    else
        rm -f "$project_dir/target/release/flow-whisper-worker-gpu"
        printf 'Vulkan worker build unavailable; installing the CPU fallback.\n' >&2
    fi
fi
install -d -m 0755 "$bin_dir" "$applications_dir" "$icons_dir" "$autostart_dir"
install -m 0755 "$project_dir/target/release/flow-linux" "$bin_dir/flow-linux"
install -m 0755 "$project_dir/target/release/flowctl" "$bin_dir/flowctl"
install -m 0755 "$project_dir/target/release/flow-whisper-worker" "$bin_dir/flow-whisper-worker"
if [ -f "$project_dir/target/release/flow-whisper-worker-gpu" ]; then
    install -m 0755 "$project_dir/target/release/flow-whisper-worker-gpu" "$bin_dir/flow-whisper-worker-gpu"
fi

sed "s|@EXEC@|$bin_dir/flowctl|g" "$project_dir/packaging/io.flowlinux.Flow.desktop.in" > "$applications_dir/io.flowlinux.Flow.desktop"
chmod 0644 "$applications_dir/io.flowlinux.Flow.desktop"
sed "s|@EXEC@|$bin_dir/flow-linux|g" "$project_dir/packaging/io.flowlinux.Flow-autostart.desktop.in" > "$autostart_dir/io.flowlinux.Flow.desktop"
chmod 0644 "$autostart_dir/io.flowlinux.Flow.desktop"
install -m 0644 "$project_dir/packaging/io.flowlinux.Flow.svg" "$icons_dir/io.flowlinux.Flow.svg"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$applications_dir" || true

printf 'Installed Flow Linux in %s\n' "$bin_dir"
printf 'Run: %s/flowctl doctor\n' "$bin_dir"
printf 'Then: %s/flowctl install-model small.en\n' "$bin_dir"
printf 'Flow Linux will start automatically at your next sign-in.\n'
