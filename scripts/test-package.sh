#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-$project_dir/target}"
release_dir="$target_dir/deb-build/release"

# Include CMake's cache because its CPU options survive subsequent cargo builds.
native_state() {
    local file
    for file in "$target_dir"/{release,accelerated/release}/{mumbl-*-worker*,build/transcribe-cpp-sys-*/out/build/CMakeCache.txt}; do
        if [[ -f "$file" ]]; then sha256sum "$file"; fi
    done
}
before="$(native_state)"
package_path="$("$project_dir/scripts/package-deb.sh" | tail -1)"
test -f "$package_path"
if [[ "$(native_state)" != "$before" ]]; then
    echo 'Packaging modified a local worker or its build cache.' >&2
    exit 1
fi

unpacked="$(mktemp -d)"
trap 'rm -rf -- "$unpacked"' EXIT
dpkg-deb --extract "$package_path" "$unpacked"

version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$project_dir/Cargo.toml" | head -1)"
test "$(dpkg-deb --field "$package_path" Package)" = mumbl
test "$(dpkg-deb --field "$package_path" Version)" = "$version"
test "$(dpkg-deb --field "$package_path" Architecture)" = amd64
for binary in mumbl mumblctl mumbl-whisper-worker mumbl-parakeet-worker; do
    test -x "$unpacked/usr/bin/$binary"
    cmp "$release_dir/$binary" "$unpacked/usr/bin/$binary"
done
test -f "$unpacked/usr/share/icons/hicolor/scalable/apps/io.mumbl.Mumbl.svg"
test -f "$unpacked/usr/share/icons/hicolor/256x256/apps/io.mumbl.Mumbl.png"
test -f "$unpacked/usr/share/mumbl/71-mumbl-keyboard.rules"
# Removing the package withdraws keyboard access; upgrades and edited rules keep it.
dpkg-deb --control "$package_path" "$unpacked/DEBIAN"
rule="$unpacked/etc/udev/rules.d/71-mumbl-keyboard.rules"
install -D -m 0644 "$unpacked/usr/share/mumbl/71-mumbl-keyboard.rules" "$rule"
DPKG_ROOT="$unpacked" "$unpacked/DEBIAN/prerm" upgrade 99
test -f "$rule"
DPKG_ROOT="$unpacked" "$unpacked/DEBIAN/prerm" remove
test ! -e "$rule"
DPKG_ROOT="$unpacked" "$unpacked/DEBIAN/prerm" remove
echo '# edited' > "$rule"
DPKG_ROOT="$unpacked" "$unpacked/DEBIAN/prerm" remove
test -f "$rule"
test -f "$unpacked/usr/share/doc/mumbl/transcribe-cpp/LICENSE"
test -f "$unpacked/usr/share/doc/mumbl/transcribe-cpp/THIRD-PARTY-LICENSES.md"
test -x "$unpacked/usr/share/mumbl/enable-wayland-hold.sh"
grep -Fxq 'Exec=/usr/bin/mumblctl show' "$unpacked/usr/share/applications/io.mumbl.Mumbl.desktop"
grep -Fxq 'Exec=/usr/bin/mumbl' "$unpacked/etc/xdg/autostart/io.mumbl.Mumbl.desktop"

for worker in mumbl-whisper-worker mumbl-parakeet-worker; do
    if [ -f "$release_dir/$worker-gpu" ]; then
        test -x "$unpacked/usr/bin/$worker-gpu"
        cmp "$release_dir/$worker-gpu" "$unpacked/usr/bin/$worker-gpu"
    else
        test ! -e "$unpacked/usr/bin/$worker-gpu"
    fi
done

printf 'Package structure verified: %s\n' "$package_path"
