#!/usr/bin/env bash
# Keep ignored disk images, build products and private SSH files out of the
# Nix store while including Ratconf's active (gitignored) configuration.
set -euo pipefail
firmware=$1
shift
source_dir=$(mktemp -d)
trap 'rm -rf "$source_dir"' EXIT
git ls-files -z | tar --null -T - -cf - | tar -C "$source_dir" -xf -
cp .config "$source_dir/"
nix run "path:$source_dir#$firmware" -- "$@"
