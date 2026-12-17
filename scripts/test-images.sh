#!/usr/bin/env bash
# Exercise both package layouts and the selected initramfs, including parallel
# prerequisites. Run with GNU_CORE_UTILS=y to repeat for the GNU image.
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

make -j4 image-bios image-uefi iso | tee "$work/build.log"
test "$(grep -c 'ratconf -- olddefconfig$' "$work/build.log")" = 1
bios=target/images/bios
uefi=target/images/uefi
archive=target/initramfs.cpio
case "${GNU_CORE_UTILS:-n}" in
    y|yes|true|1) archive=target/initramfs-gnu.cpio ;;
esac
cmp "$archive" "$bios/initramfs.cpio"
cmp "$archive" "$uefi/saeos/initramfs.cpio"
grub-file --is-x86-multiboot "$bios/saeos.bin"
readelf -h "$bios/saeos.elf" | grep 'ELF64'
objdump -p "$uefi/EFI/BOOT/BOOTX64.EFI" >"$work/headers"
grep -i 'EFI application' "$work/headers"
cargo run --quiet -p mkinitramfs -- list "$archive" >"$work/list"
if grep -E ' /test/| /etc/ssh/.*_key$| /[^ ]*/\.ssh/' "$work/list"; then
    echo "unexpected test fixture or SSH credential" >&2
    exit 1
fi
xorriso -osirrox on -indev target/saeos.iso -extract /boot/initramfs.cpio "$work/iso.cpio"
cmp "$archive" "$work/iso.cpio"

# Reuse the just-built packages without triggering another port build.
for firmware in bios uefi; do
    dest="$work/install $firmware"
    make -o image install-image BOOT="$firmware" DESTDIR="$dest"
    diff -r "target/images/$firmware" "$dest"
    touch "$dest/unrelated"
    make -o image install-image BOOT="$firmware" DESTDIR="$dest"
    test -f "$dest/unrelated"
done
for dest in '' / /tmp/..; do
    if make check-destdir DESTDIR="$dest" 2>"$work/error"; then
        echo "unsafe DESTDIR accepted: $dest" >&2
        exit 1
    fi
    grep -q "requires a non-root DESTDIR" "$work/error"
done
