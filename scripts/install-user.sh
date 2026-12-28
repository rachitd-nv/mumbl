#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then
    printf 'Mumbl currently supports Linux x86-64 only.\n' >&2
    exit 1
fi
if [ "$(id -u)" -eq 0 ]; then
    printf 'Run this installer as your desktop user, not as root. It will request sudo for system packages.\n' >&2
    exit 1
fi
bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
applications_dir="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
icons_root="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor"
scalable_icons_dir="$icons_root/scalable/apps"
raster_icons_dir="$icons_root/256x256/apps"
# Match dirs::config_dir() in the desktop app, including invalid relative paths.
config_home="$HOME/.config"
if [[ "${XDG_CONFIG_HOME:-}" == /* ]]; then config_home="$XDG_CONFIG_HOME"; fi
autostart_dir="$config_home/autostart"
setup_dir="${XDG_DATA_HOME:-$HOME/.local/share}/mumbl/setup"

# Build tools, audio capture, notifications, monitor lookup, and the X11 and
# Wayland clipboard/paste helpers. Without xdotool the dash cannot be placed
# at the bottom of the screen and automatic paste falls back to the clipboard.
packages=(
    build-essential cmake clang libclang-dev pkg-config
    ca-certificates curl pulseaudio-utils libnotify-bin x11-xserver-utils
    xdotool xclip wl-clipboard wtype xdg-utils
    libstdc++6 libgl1 libegl1 libxkbcommon0 libxkbcommon-x11-0
    libwayland-client0 libx11-6 libx11-xcb1 libxcb1 libxcursor1 libxi6
)
if command -v apt-get >/dev/null 2>&1 && command -v dpkg-query >/dev/null 2>&1; then
    missing=()
    for package in "${packages[@]}"; do
        if ! dpkg-query -W -f='${Status}' "$package" 2>/dev/null | grep -q 'ok installed'; then
            missing+=("$package")
        fi
    done
    if [ "${#missing[@]}" -gt 0 ]; then
        printf 'Installing system packages: %s\n' "${missing[*]}"
        sudo apt-get update
        sudo apt-get install -y "${missing[@]}"
    fi
else
    printf 'Automatic dependency installation requires Debian or Ubuntu with apt and dpkg.\nInstall equivalents of: %s\n' "${packages[*]}" >&2
    exit 1
fi

if [ -f "$HOME/.cargo/env" ]; then
    # shellcheck source=/dev/null
    . "$HOME/.cargo/env"
fi
if ! command -v rustup >/dev/null 2>&1; then
    printf 'Installing Rust using rustup.\n'
    rustup_installer="$(mktemp)"
    trap 'rm -f -- "$rustup_installer"' EXIT
    curl --proto '=https' --tlsv1.2 --fail --location --silent --show-error https://sh.rustup.rs --output "$rustup_installer"
    RUSTUP_INIT_SKIP_PATH_CHECK=yes sh "$rustup_installer" -y --profile minimal --default-toolchain none
    rm -f -- "$rustup_installer"
    trap - EXIT
    # shellcheck source=/dev/null
    . "$HOME/.cargo/env"
fi
export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v cargo >/dev/null 2>&1; then
    printf 'Rust installation did not provide cargo.\n' >&2
    exit 1
fi
rustup toolchain install 1.95.0 --no-update --profile minimal --component clippy --component rustfmt

"$project_dir/scripts/build-release.sh"
release_dir="${CARGO_TARGET_DIR:-$project_dir/target}/release"

# Only bootstrap new profiles. An upgrade must not require a download of
# the current default when the user already chose a different model.
profile="$config_home/mumbl/config.json"
if [[ ! -e "$profile" && ! -L "$profile" ]]; then
    "$release_dir/mumblctl" install-model
fi

install -d -m 0755 "$bin_dir" "$applications_dir" "$scalable_icons_dir" "$raster_icons_dir" "$autostart_dir" "$setup_dir"
install -m 0755 "$release_dir/mumbl" "$bin_dir/mumbl"
install -m 0755 "$release_dir/mumblctl" "$bin_dir/mumblctl"
notices="${XDG_DATA_HOME:-$HOME/.local/share}/mumbl/transcribe-cpp"
install -d -m 0755 "$notices"
install -m 0644 "$project_dir/packaging/transcribe-cpp/"{LICENSE,THIRD-PARTY-LICENSES.md} "$notices/"
for worker in mumbl-whisper-worker mumbl-parakeet-worker; do
    install -m 0755 "$release_dir/$worker" "$bin_dir/$worker"
    if [ -f "$release_dir/$worker-gpu" ]; then
        install -m 0755 "$release_dir/$worker-gpu" "$bin_dir/$worker-gpu"
    else
        rm -f -- "$bin_dir/$worker-gpu"
    fi
done

sed "s|@EXEC@|$bin_dir/mumblctl|g" "$project_dir/packaging/io.mumbl.Mumbl.desktop.in" > "$applications_dir/io.mumbl.Mumbl.desktop"
chmod 0644 "$applications_dir/io.mumbl.Mumbl.desktop"
autostart_entry="$autostart_dir/io.mumbl.Mumbl.desktop"
# Keep "Launch at login" off if the tray menu or GNOME turned it off.
autostart_off=$(grep -sxE 'Hidden=true|X-GNOME-Autostart-enabled=false' "$autostart_entry" || true)
sed "s|@EXEC@|$bin_dir/mumbl|g" "$project_dir/packaging/io.mumbl.Mumbl-autostart.desktop.in" > "$autostart_entry"
[ -z "$autostart_off" ] || echo 'Hidden=true' >> "$autostart_entry"
chmod 0644 "$autostart_dir/io.mumbl.Mumbl.desktop"
install -m 0644 "$project_dir/packaging/io.mumbl.Mumbl.svg" "$scalable_icons_dir/io.mumbl.Mumbl.svg"
install -m 0644 "$project_dir/packaging/io.mumbl.Mumbl.png" "$raster_icons_dir/io.mumbl.Mumbl.png"
install -m 0755 "$project_dir/scripts/enable-wayland-hold.sh" "$setup_dir/enable-wayland-hold.sh"
install -m 0644 "$project_dir/packaging/71-mumbl-keyboard.rules" "$setup_dir/71-mumbl-keyboard.rules"
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$icons_root" || true
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$applications_dir" || true

# setsid alone leaves Mumbl in the caller's cgroup, so it was killed whenever
# the terminal or agent session that ran this script was stopped. Its own
# user scope detaches it, and the journal keeps its output for crash reports
# (journalctl --user -t mumbl).
launch_mumbl() {
    if systemd-run --user --scope --quiet --collect true >/dev/null 2>&1 \
        && command -v systemd-cat >/dev/null 2>&1; then
        setsid systemd-run --user --scope --quiet --collect \
            systemd-cat --identifier=mumbl "$bin_dir/mumbl" >/dev/null 2>&1 < /dev/null &
    else
        setsid "$bin_dir/mumbl" >/dev/null 2>&1 < /dev/null &
    fi
}

# Pick up the new binaries in a running session instead of waiting for sign-in.
if pgrep -u "$(id -u)" -x mumbl >/dev/null 2>&1; then
    pkill -u "$(id -u)" -x mumbl || true
    for _ in $(seq 50); do
        pgrep -u "$(id -u)" -x mumbl >/dev/null 2>&1 || break
        sleep 0.1
    done
    launch_mumbl
    printf 'Restarted Mumbl.\n'
elif [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && [ -n "${XDG_RUNTIME_DIR:-}" ]; then
    launch_mumbl
    printf 'Started Mumbl.\n'
fi

printf 'Installed Mumbl in %s\n' "$bin_dir"
printf 'Check the setup with: %s/mumblctl doctor\n' "$bin_dir"
printf 'Mumbl is configured to start automatically at sign-in.\n'
