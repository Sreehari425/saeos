#!/usr/bin/env bash
# Download and verify upstream Wayland stack tarballs into <ports-root>/distfiles/.
set -euo pipefail
port="$(cd -- "$(dirname -- "$0")" && pwd)"
root="$(realpath -m "$1")"
mkdir -p "$root/distfiles"

urls=(
    "libffi-3.4.6.tar.gz|https://github.com/libffi/libffi/releases/download/v3.4.6/libffi-3.4.6.tar.gz"
    "wayland-1.23.1.tar.xz|https://gitlab.freedesktop.org/wayland/wayland/-/releases/1.23.1/downloads/wayland-1.23.1.tar.xz"
    "wayland-protocols-1.38.tar.xz|https://gitlab.freedesktop.org/wayland/wayland-protocols/-/releases/1.38/downloads/wayland-protocols-1.38.tar.xz"
    "pixman-0.44.2.tar.gz|https://www.cairographics.org/releases/pixman-0.44.2.tar.gz"
    "libxkbcommon-1.7.0.tar.xz|https://xkbcommon.org/download/libxkbcommon-1.7.0.tar.xz"
    "xkeyboard-config-2.43.tar.xz|https://xorg.freedesktop.org/archive/individual/data/xkeyboard-config/xkeyboard-config-2.43.tar.xz"
    "wlroots-0.18.2.tar.gz|https://gitlab.freedesktop.org/wlroots/wlroots/-/releases/0.18.2/downloads/wlroots-0.18.2.tar.gz"
)

for entry in "${urls[@]}"; do
    name="${entry%%|*}"
    url="${entry#*|}"
    dest="$root/distfiles/$name"
    if [[ ! -f "$dest" ]]; then
        tmp="$(mktemp "$dest.XXXXXX")"
        echo "Fetching $name..."
        curl -4 --connect-timeout 20 --fail --show-error --silent --location "$url" --output "$tmp"
        mv -- "$tmp" "$dest"
    fi
done

if [[ -f "$port/distfiles.sha256" ]]; then
    (cd "$root/distfiles" && sha256sum -c "$port/distfiles.sha256")
fi
