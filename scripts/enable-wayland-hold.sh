#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
if [ -f "$script_dir/71-mumbl-keyboard.rules" ]; then
    rule="$script_dir/71-mumbl-keyboard.rules"
else
    rule="$script_dir/../packaging/71-mumbl-keyboard.rules"
fi
destination="/etc/udev/rules.d/71-mumbl-keyboard.rules"

if [ "$(id -u)" -ne 0 ]; then
    printf 'Run this command with sudo or pkexec after reviewing the keyboard-access notice.\n' >&2
    exit 1
fi
printf 'This grants the active desktop user read access to raw keyboard events, including typed keys.\n'
install -m 0644 "$rule" "$destination"
udevadm control --reload-rules
udevadm trigger --subsystem-match=input --sysname-match='event*' --action=add
udevadm settle
printf 'Keyboard access rule installed. Restart Mumbl; reconnect the keyboard or sign out and back in if access is not yet active.\n'
