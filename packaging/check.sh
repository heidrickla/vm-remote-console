#!/usr/bin/env bash
# check.sh <package> <newer package>: on a clean Debian, Ubuntu or Arch machine, as root: install,
# start, upgrade, start, remove. It installs Xvfb and xdotool to see the window, so use a throwaway one.
set -euo pipefail
old=$(realpath "$1"); new=$(realpath "$2")
if command -v pacman >/dev/null; then
    pacman -Syu --noconfirm --needed xorg-server-xvfb xdotool vulkan-swrast >/dev/null
    install() { pacman -U --noconfirm "$1" >/dev/null; }
    remove() { pacman -R --noconfirm vm-remote-console >/dev/null; }
    version() { pacman -Q vm-remote-console; }
else
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends xvfb xauth xdotool >/dev/null
    install() { apt-get install -y -qq --no-install-recommends "$1" >/dev/null; }
    remove() { apt-get purge -y -qq vm-remote-console >/dev/null; }
    version() { dpkg-query -W vm-remote-console; }
fi

# A window that stays up for five seconds: a missing library ends the program before that.
starts() {
    local log; log=$(mktemp)
    timeout 60 xvfb-run -a -s '-screen 0 1280x900x24' sh -c '
        vm-remote-console & app=$!
        xdotool search --sync --onlyvisible --name "^VM Remote Console$" >/dev/null
        sleep 5; kill -0 $app && kill $app' > "$log" 2>&1 || { cat "$log"; echo "FAILED: no window"; exit 1; }
    echo "started: $(version)"
}

install "$old"; version; starts
config=${XDG_CONFIG_HOME:-$HOME/.config}/vm-remote-console
mkdir -p "$config"; touch "$config/kept"
install "$new"; version; starts
remove
left=$(find /usr -name '*vm-remote-console*')
[ -z "$left" ] || { echo "FAILED: left behind: $left"; exit 1; }
[ -e "$config/kept" ] || { echo "FAILED: the settings were removed"; exit 1; }
echo "OK: installed, started, upgraded, started and removed; the settings stayed"
