#!/usr/bin/env bash
# Exercise the real installer without touching the desktop, network or toolchain.
set -euo pipefail

project_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT
cd "$scratch"
export HOME="$scratch/home" CARGO_TARGET_DIR="$scratch/build"
export XDG_BIN_HOME="$HOME/bin" XDG_DATA_HOME="$HOME/data"
unset DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR XDG_CONFIG_HOME
export PATH="$scratch/stubs:/usr/bin:/bin"
release_dir="$CARGO_TARGET_DIR/release"
mkdir -p "$scratch/stubs" "$scratch/scripts" "$release_dir" "$XDG_BIN_HOME"
cp "$project_dir/scripts/"{install-user,enable-wayland-hold}.sh "$scratch/scripts/"
ln -s "$project_dir/packaging" "$scratch/packaging"
ln -s /bin/true "$scratch/scripts/build-release.sh"
for cmd in apt-get cargo rustup gtk-update-icon-cache update-desktop-database; do
    ln -s /bin/true "$scratch/stubs/$cmd"
done
for cmd in sudo curl pgrep pkill setsid; do
    ln -s /bin/false "$scratch/stubs/$cmd"
done
printf '#!/bin/sh\necho 1000\n' > "$scratch/stubs/id"
printf '#!/bin/sh\necho install ok installed\n' > "$scratch/stubs/dpkg-query"
chmod +x "$scratch/stubs/"{id,dpkg-query}
for binary in mumbl mumbl-whisper-worker mumbl-parakeet-worker; do
    cp /bin/true "$release_dir/$binary"
done

installer="$scratch/scripts/install-user.sh"
printf 'old binary\n' > "$XDG_BIN_HOME/mumbl"
cp /bin/false "$release_dir/mumblctl"
if "$installer" >/dev/null; then
    echo 'A failed initial model download must fail the install.' >&2
    exit 1
fi
grep -Fxq 'old binary' "$XDG_BIN_HOME/mumbl"

# A fresh profile gets the CLI default exactly once.
cat > "$release_dir/mumblctl" <<'EOF'
#!/bin/sh
echo "$*" >> "$HOME/model-calls"
EOF
"$installer" >/dev/null
test "$(cat "$HOME/model-calls")" = install-model
cmp "$release_dir/mumbl" "$XDG_BIN_HOME/mumbl"

# Simulate an offline upgrade with a saved Whisper profile in either location.
cp /bin/false "$release_dir/mumblctl"
export XDG_CONFIG_HOME="$HOME/custom"
for config in "$XDG_CONFIG_HOME" "$HOME/.config"; do
    mkdir -p "$config/mumbl"
    profile='{"model":"large-v3-turbo-q5_0","language":"fr"}'
    echo "$profile" > "$config/mumbl/config.json"
    "$installer" >/dev/null
    test "$(cat "$config/mumbl/config.json")" = "$profile"
    cmp "$release_dir/mumblctl" "$XDG_BIN_HOME/mumblctl"
    unset XDG_CONFIG_HOME
done
XDG_CONFIG_HOME=relative "$installer" >/dev/null

# An upgrade keeps "Launch at login" off when the tray turned it off.
autostart="$HOME/.config/autostart/io.mumbl.Mumbl.desktop"
for off in 'Hidden=true' 'X-GNOME-Autostart-enabled=false'; do
    sed -i '/^Hidden=/d; s/^X-GNOME-Autostart-enabled=.*/X-GNOME-Autostart-enabled=true/' "$autostart"
    echo "$off" >> "$autostart"
    "$installer" >/dev/null
    test "$(grep -cx 'Hidden=true' "$autostart")" = 1
    grep -Fxq "Exec=$XDG_BIN_HOME/mumbl" "$autostart"
done
echo 'Fresh installation, offline profile upgrades and autostart preference verified.'
