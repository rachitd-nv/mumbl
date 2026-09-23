#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
applications_dir="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
icons_root="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor"
scalable_icons_dir="$icons_root/scalable/apps"
raster_icons_dir="$icons_root/256x256/apps"
autostart_dir="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
setup_dir="${XDG_DATA_HOME:-$HOME/.local/share}/mumbl/setup"

# Build tools, audio capture, notifications, monitor lookup, and the X11 and
# Wayland clipboard/paste helpers. Without xdotool the dash cannot be placed
# at the bottom of the screen and automatic paste falls back to the clipboard.
packages=(
    build-essential cmake clang libclang-dev pkg-config
    curl pulseaudio-utils libnotify-bin x11-xserver-utils
    xdotool xclip wl-clipboard wtype
)
if command -v apt-get >/dev/null 2>&1; then
    missing=()
    for package in "${packages[@]}"; do
        if ! dpkg-query -W -f='${Status}' "$package" 2>/dev/null | grep -q 'ok installed'; then
            missing+=("$package")
        fi
    done
    if [ "${#missing[@]}" -gt 0 ]; then
        printf 'Installing system packages: %s\n' "${missing[*]}"
        sudo apt-get install -y "${missing[@]}"
    fi
else
    printf 'apt-get not found; install the equivalents of these packages yourself: %s\n' "${packages[*]}" >&2
fi

if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
    # shellcheck source=/dev/null
    . "$HOME/.cargo/env"
fi
if ! command -v cargo >/dev/null 2>&1; then
    printf 'cargo not found; install Rust from https://rustup.rs and run this script again.\n' >&2
    exit 1
fi

cargo build --release --workspace --manifest-path "$project_dir/Cargo.toml"
accelerated_target="$project_dir/target/accelerated"
if command -v nvidia-smi >/dev/null 2>&1 && [ -f /usr/local/cuda/include/cublas_v2.h ]; then
    cuda_arch="$(nvidia-smi --query-gpu=compute_cap --format=csv,noheader | head -1 | tr -d '.')"
    PATH="/usr/local/cuda/bin:$PATH" CMAKE_CUDA_ARCHITECTURES="$cuda_arch" CARGO_TARGET_DIR="$accelerated_target" cargo build --release --package mumbl-whisper-worker --features cuda --manifest-path "$project_dir/Cargo.toml"
    cp "$accelerated_target/release/mumbl-whisper-worker" "$project_dir/target/release/mumbl-whisper-worker-gpu"
elif [ -f /usr/include/vulkan/vulkan_core.h ] && [ "0$(sed -n 's/^#define VK_HEADER_VERSION \([0-9][0-9]*\)$/\1/p' /usr/include/vulkan/vulkan_core.h | head -1)" -ge 280 ]; then
    if CARGO_TARGET_DIR="$accelerated_target" cargo build --release --package mumbl-whisper-worker --features vulkan --manifest-path "$project_dir/Cargo.toml"; then
        cp "$accelerated_target/release/mumbl-whisper-worker" "$project_dir/target/release/mumbl-whisper-worker-gpu"
    else
        rm -f "$project_dir/target/release/mumbl-whisper-worker-gpu"
        printf 'Vulkan worker build unavailable; installing the CPU fallback.\n' >&2
    fi
fi
install -d -m 0755 "$bin_dir" "$applications_dir" "$scalable_icons_dir" "$raster_icons_dir" "$autostart_dir" "$setup_dir"
install -m 0755 "$project_dir/target/release/mumbl" "$bin_dir/mumbl"
install -m 0755 "$project_dir/target/release/mumblctl" "$bin_dir/mumblctl"
install -m 0755 "$project_dir/target/release/mumbl-whisper-worker" "$bin_dir/mumbl-whisper-worker"
if [ -f "$project_dir/target/release/mumbl-whisper-worker-gpu" ]; then
    install -m 0755 "$project_dir/target/release/mumbl-whisper-worker-gpu" "$bin_dir/mumbl-whisper-worker-gpu"
fi

sed "s|@EXEC@|$bin_dir/mumblctl|g" "$project_dir/packaging/io.mumbl.Mumbl.desktop.in" > "$applications_dir/io.mumbl.Mumbl.desktop"
chmod 0644 "$applications_dir/io.mumbl.Mumbl.desktop"
sed "s|@EXEC@|$bin_dir/mumbl|g" "$project_dir/packaging/io.mumbl.Mumbl-autostart.desktop.in" > "$autostart_dir/io.mumbl.Mumbl.desktop"
chmod 0644 "$autostart_dir/io.mumbl.Mumbl.desktop"
install -m 0644 "$project_dir/packaging/io.mumbl.Mumbl.svg" "$scalable_icons_dir/io.mumbl.Mumbl.svg"
install -m 0644 "$project_dir/packaging/io.mumbl.Mumbl.png" "$raster_icons_dir/io.mumbl.Mumbl.png"
install -m 0755 "$project_dir/scripts/enable-wayland-hold.sh" "$setup_dir/enable-wayland-hold.sh"
install -m 0644 "$project_dir/packaging/71-mumbl-keyboard.rules" "$setup_dir/71-mumbl-keyboard.rules"
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$icons_root" || true
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$applications_dir" || true

# Both downloads are skipped when the model is already installed and intact.
"$bin_dir/mumblctl" install-model large-v3-turbo-q5_0
"$bin_dir/mumblctl" install-model silero-vad || printf 'Optional Silero voice activity model not installed.\n' >&2

# Pick up the new binaries in a running session instead of waiting for sign-in.
if pgrep -u "$(id -u)" -x mumbl >/dev/null 2>&1; then
    pkill -u "$(id -u)" -x mumbl || true
    for _ in $(seq 50); do
        pgrep -u "$(id -u)" -x mumbl >/dev/null 2>&1 || break
        sleep 0.1
    done
    setsid "$bin_dir/mumbl" >/dev/null 2>&1 < /dev/null &
    printf 'Restarted Mumbl.\n'
fi

printf 'Installed Mumbl in %s\n' "$bin_dir"
printf 'Check the setup with: %s/mumblctl doctor\n' "$bin_dir"
printf 'Mumbl will start automatically at your next sign-in.\n'
