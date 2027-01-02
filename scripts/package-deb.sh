#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$project_dir/Cargo.toml" | head -1)"
package_root="$project_dir/target/package/mumbl_${version}_amd64"
deb_target="${CARGO_TARGET_DIR:-$project_dir/target}/deb-build"
release_dir="$deb_target/release"

# CMake caches the portable CPU flags. Keep both worker builds separate
# from the native builds used by the local installer.
CARGO_TARGET_DIR="$deb_target" \
TRANSCRIBE_CMAKE_ARGS="${TRANSCRIBE_CMAKE_ARGS:+$TRANSCRIBE_CMAKE_ARGS }-DGGML_NATIVE=OFF -DTRANSCRIBE_X86_CONSERVATIVE=ON" \
    "$project_dir/scripts/build-release.sh"
rm -rf -- "$package_root"
install -d -m 0755 "$package_root/DEBIAN" "$package_root/usr/bin" "$package_root/usr/share/applications" "$package_root/usr/share/icons/hicolor/scalable/apps" "$package_root/usr/share/icons/hicolor/256x256/apps" "$package_root/usr/share/doc/mumbl" "$package_root/usr/share/mumbl" "$package_root/etc/xdg/autostart"
install -m 0755 "$release_dir/mumbl" "$package_root/usr/bin/mumbl"
install -m 0755 "$release_dir/mumblctl" "$package_root/usr/bin/mumblctl"
for worker in mumbl-whisper-worker mumbl-parakeet-worker; do
    install -m 0755 "$release_dir/$worker" "$package_root/usr/bin/$worker"
    if [ -f "$release_dir/$worker-gpu" ]; then
        install -m 0755 "$release_dir/$worker-gpu" "$package_root/usr/bin/$worker-gpu"
    fi
done
sed 's|@EXEC@|/usr/bin/mumblctl|g' "$project_dir/packaging/io.mumbl.Mumbl.desktop.in" > "$package_root/usr/share/applications/io.mumbl.Mumbl.desktop"
sed 's|@EXEC@|/usr/bin/mumbl|g' "$project_dir/packaging/io.mumbl.Mumbl-autostart.desktop.in" > "$package_root/etc/xdg/autostart/io.mumbl.Mumbl.desktop"
chmod 0644 "$package_root/usr/share/applications/io.mumbl.Mumbl.desktop" "$package_root/etc/xdg/autostart/io.mumbl.Mumbl.desktop"
install -m 0644 "$project_dir/packaging/io.mumbl.Mumbl.svg" "$package_root/usr/share/icons/hicolor/scalable/apps/io.mumbl.Mumbl.svg"
install -m 0644 "$project_dir/packaging/io.mumbl.Mumbl.png" "$package_root/usr/share/icons/hicolor/256x256/apps/io.mumbl.Mumbl.png"
install -m 0755 "$project_dir/scripts/enable-wayland-hold.sh" "$package_root/usr/share/mumbl/enable-wayland-hold.sh"
install -m 0644 "$project_dir/packaging/71-mumbl-keyboard.rules" "$package_root/usr/share/mumbl/71-mumbl-keyboard.rules"
install -m 0644 "$project_dir/README.md" "$package_root/usr/share/doc/mumbl/README.md"
install -m 0644 "$project_dir/LICENSE" "$package_root/usr/share/doc/mumbl/copyright"
install -d -m 0755 "$package_root/usr/share/doc/mumbl/transcribe-cpp"
install -m 0644 "$project_dir/packaging/transcribe-cpp/"{LICENSE,THIRD-PARTY-LICENSES.md} "$package_root/usr/share/doc/mumbl/transcribe-cpp/"
install -m 0644 "$project_dir/apps/desktop/assets/fonts/Inter-LICENSE.txt" "$package_root/usr/share/doc/mumbl/Inter-LICENSE.txt"

installed_size="$(du -sk "$package_root/usr" | cut -f1)"
cat > "$package_root/DEBIAN/control" <<EOF
Package: mumbl
Version: $version
Section: utils
Priority: optional
Architecture: amd64
Installed-Size: $installed_size
Maintainer: Mumbl contributors
Depends: libc6, libgcc-s1, libstdc++6, libgl1, libegl1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, pulseaudio-utils, curl, ca-certificates, xdotool, xclip, x11-xserver-utils, wl-clipboard, wtype, libnotify-bin, xdg-utils
Description: Offline-first voice dictation for Linux
 Native desktop dictation with local Whisper and Parakeet recognition, recovery, and
 capability-aware text delivery for GNOME and KDE.
EOF
install -m 0755 "$project_dir/packaging/deb-prerm" "$package_root/DEBIAN/prerm"

dpkg-deb --root-owner-group --build "$package_root" "$project_dir/target/package/mumbl_${version}_amd64.deb"
printf '%s\n' "$project_dir/target/package/mumbl_${version}_amd64.deb"
