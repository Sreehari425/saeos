#!/usr/bin/env bash
set -euo pipefail
nasm="${HOST_NASM:-nasm}"
if [[ "$("$nasm" -v)" != 'NASM version 3.02'* ]]; then
    printf 'The reference comparison requires host NASM 3.02 (set HOST_NASM).\n' >&2
    exit 1
fi
nasm="$(command -v "$nasm")"
nasm="$(realpath "$nasm")"
assembly=kernel/src/arch/x86_64
fixture="$1"
mkdir -p "$fixture/assembly" "$fixture/reference" "$fixture/tmp"
cp "$assembly/boot.asm" "$assembly/ap_trampoline.asm" "$assembly/context/switch.asm" \
    "$assembly/context/interrupt.asm" userspace/c-sdk/{Assembly,Jobserver,Jobserver-child}.mk "$fixture/assembly/"
cd "$fixture/assembly"
"$nasm" -f elf64 -o ../reference/boot.o boot.asm
"$nasm" -f elf64 -o ../reference/switch.o switch.asm
"$nasm" -f elf64 -o ../reference/interrupt.o interrupt.asm
"$nasm" -f win64 -o ../reference/switch.obj switch.asm
"$nasm" -f win64 -o ../reference/interrupt.obj interrupt.asm
"$nasm" -f bin -o ../reference/ap_trampoline.bin ap_trampoline.asm
