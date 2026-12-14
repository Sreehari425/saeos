#!/usr/bin/env python3
"""Verify that a QEMU P6 PPM screendump contains at least N pixels of a given hex RGB color."""
import sys
from pathlib import Path


def main() -> int:
    if len(sys.argv) != 4:
        print(f"usage: {sys.argv[0]} <ppm-path> <rrggbb> <min-pixels>", file=sys.stderr)
        return 2
    ppm_path = Path(sys.argv[1])
    target = bytes.fromhex(sys.argv[2])
    min_pixels = int(sys.argv[3])
    if len(target) != 3:
        print(f"invalid hex color: {sys.argv[2]}", file=sys.stderr)
        return 2

    data = ppm_path.read_bytes()
    idx = 0
    tokens = []
    while len(tokens) < 4:
        while data[idx] in b" \t\r\n":
            idx += 1
        if data[idx : idx + 1] == b"#":
            while data[idx : idx + 1] != b"\n":
                idx += 1
            continue
        start = idx
        while data[idx] not in b" \t\r\n":
            idx += 1
        tokens.append(data[start:idx].decode())
    if tokens[0] != "P6":
        print(f"unexpected PPM format: {tokens[0]}", file=sys.stderr)
        return 1
    idx += 1  # single whitespace after maxval
    width, height = int(tokens[1]), int(tokens[2])
    raw = data[idx:]
    matched = sum(1 for i in range(0, len(raw), 3) if raw[i : i + 3] == target)
    print(f"wayland-screendump: {ppm_path.name} ({width}x{height}): #{sys.argv[2]} = {matched} pixels (min {min_pixels})")
    if matched < min_pixels:
        print("wayland-screendump: FAIL", file=sys.stderr)
        return 1
    print("wayland-screendump: PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
