#!/usr/bin/env bash
set -euo pipefail
root="$(realpath -m "$1")"
name=cacert-2026-12-03.pem
sha=e356a5219f234da64b8589947e3a6f1ed9fc0906358c8d354d804bf3c0ff2f12
mkdir -p "$root/distfiles"
file="$root/distfiles/$name"
if [[ ! -f "$file" ]]; then
    tmp="$(mktemp "$file.XXXXXX")"
    trap 'rm -f "$tmp"' EXIT
    curl --fail --location --silent --show-error "https://curl.se/ca/$name" -o "$tmp"
    printf '%s  %s\n' "$sha" "$tmp" | sha256sum -c -
    mv "$tmp" "$file"
fi
printf '%s  %s\n' "$sha" "$file" | sha256sum -c -
