#!/usr/bin/env bash
set -euo pipefail
port=$(realpath "$(dirname "$0")")
mkdir -p "$1/distfiles"
cd "$1/distfiles"
while read -r url; do
    file=${url##*/}
    [[ -e $file ]] || {
        curl -4 -fsSL --retry 2 "$url" -o "$file.part"
        mv "$file.part" "$file"
    }
done < "$port/sources"
sha256sum -c "$port/distfiles.sha256"
