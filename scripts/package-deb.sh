#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$project_dir/Cargo.toml" | head -1)"
package_root="$project_dir/target/package/mumbl_${version}_amd64"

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
        printf 'Vulkan worker build unavailable; packaging the CPU fallback.\n' >&2
    fi
fi
rm -rf -- "$package_root"
install -d -m 0755 "$package_root/DEBIAN" "$package_root/usr/bin" "$package_root/usr/share/applications" "$package_root/usr/share/icons/hicolor/scalable/apps" "$package_root/usr/share/icons/hicolor/256x256/apps" "$package_root/usr/share/doc/mumbl" "$package_root/usr/share/mumbl" "$package_root/etc/xdg/autostart"
install -m 0755 "$project_dir/target/release/mumbl" "$package_root/usr/bin/mumbl"
install -m 0755 "$project_dir/target/release/mumblctl" "$package_root/usr/bin/mumblctl"
install -m 0755 "$project_dir/target/release/mumbl-whisper-worker" "$package_root/usr/bin/mumbl-whisper-worker"
if [ -f "$project_dir/target/release/mumbl-whisper-worker-gpu" ]; then
    install -m 0755 "$project_dir/target/release/mumbl-whisper-worker-gpu" "$package_root/usr/bin/mumbl-whisper-worker-gpu"
fi
sed 's|@EXEC@|/usr/bin/mumblctl|g' "$project_dir/packaging/io.mumbl.Mumbl.desktop.in" > "$package_root/usr/share/applications/io.mumbl.Mumbl.desktop"
sed 's|@EXEC@|/usr/bin/mumbl|g' "$project_dir/packaging/io.mumbl.Mumbl-autostart.desktop.in" > "$package_root/etc/xdg/autostart/io.mumbl.Mumbl.desktop"
chmod 0644 "$package_root/usr/share/applications/io.mumbl.Mumbl.desktop" "$package_root/etc/xdg/autostart/io.mumbl.Mumbl.desktop"
install -m 0644 "$project_dir/packaging/io.mumbl.Mumbl.svg" "$package_root/usr/share/icons/hicolor/scalable/apps/io.mumbl.Mumbl.svg"
install -m 0644 "$project_dir/packaging/io.mumbl.Mumbl.png" "$package_root/usr/share/icons/hicolor/256x256/apps/io.mumbl.Mumbl.png"
install -m 0755 "$project_dir/scripts/enable-wayland-hold.sh" "$package_root/usr/share/mumbl/enable-wayland-hold.sh"
install -m 0644 "$project_dir/packaging/71-mumbl-keyboard.rules" "$package_root/usr/share/mumbl/71-mumbl-keyboard.rules"
install -m 0644 "$project_dir/README.md" "$package_root/usr/share/doc/mumbl/README.md"
install -m 0644 "$project_dir/LICENSE" "$package_root/usr/share/doc/mumbl/copyright"

installed_size="$(du -sk "$package_root/usr" | cut -f1)"
cat > "$package_root/DEBIAN/control" <<EOF
Package: mumbl
Version: $version
Section: utils
Priority: optional
Architecture: amd64
Installed-Size: $installed_size
Maintainer: Mumbl contributors
Depends: libc6, libgcc-s1, pulseaudio-utils, curl, xdotool, xclip, x11-xserver-utils, libnotify-bin
Recommends: wl-clipboard, wtype
Description: Offline-first voice dictation for Linux
 Native desktop dictation with local Whisper recognition, recovery, and
 capability-aware text delivery for GNOME and KDE.
EOF

dpkg-deb --root-owner-group --build "$package_root" "$project_dir/target/package/mumbl_${version}_amd64.deb"
printf '%s\n' "$project_dir/target/package/mumbl_${version}_amd64.deb"
