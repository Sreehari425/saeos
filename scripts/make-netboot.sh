#!/usr/bin/env bash
# Publish the BIOS kernel and initramfs for GRUB over PXE.
set -euo pipefail

if [[ $# -ne 3 || -z "$3" ]]; then
    echo "usage: $0 BIOS_ELF INITRAMFS TFTP_ROOT" >&2
    exit 2
fi
kernel=$1
initramfs=$2
root=$3

for tool in objcopy grub-mknetdir grub-file grub-script-check flock; do
    if ! command -v "$tool" >/dev/null; then
        echo "netboot: $tool not found (run inside nix develop)" >&2
        exit 1
    fi
done

for input in "$kernel" "$initramfs"; do
    if [[ ! -s "$input" || ! -f "$input" ]]; then
        echo "netboot: missing or empty input $input" >&2
        exit 1
    fi
done

cmdline=${CMDLINE:-}
if [[ "$cmdline" == *$'\n'* || "$cmdline" == *$'\r'* ]]; then
    echo 'netboot: CMDLINE must fit on one line' >&2
    exit 2
fi
read -r -a arguments <<< "$cmdline"

mkdir -p -- "$root"
# Serialize publishers without blocking readers or exposing a lock file over TFTP.
exec {publish_lock}<"$root"
flock -x "$publish_lock"
work=$(mktemp -d -- "$root/.publish.XXXXXX")
trap 'rm -rf -- "$work"' EXIT

mkdir -- "$work/payload"
# GRUB's Multiboot loader reads the ELF section table and seeks back for
# nonloaded sections. Keep the debug and symbol data in the original kernel.
objcopy --strip-all -O elf32-i386 "$kernel" "$work/payload/saeos.bin"
if ! grub-file --is-x86-multiboot "$work/payload/saeos.bin"; then
    echo "netboot: $kernel is not a Multiboot kernel" >&2
    exit 1
fi
cp -- "$initramfs" "$work/payload/initramfs.cpio"

payload_id=$(cd "$work/payload" && sha256sum saeos.bin initramfs.cpio | sha256sum | cut -d ' ' -f 1)
payload_path=/saeos/$payload_id
{
    printf '%s\n' 'set timeout=0' 'set default=0' 'terminal_output console' 'menuentry "SaeOS" {'
    printf '%s\n' '    echo "Loading SaeOS kernel..."'
    printf '    if multiboot %s/saeos.bin' "$payload_path"
    for argument in "${arguments[@]}"; do
        # The kernel splits on whitespace. Protect each word from GRUB expansion.
        escaped=${argument//\'/\'\\\'\'}
        printf " '%s'" "$escaped"
    done
    printf '; then\n        echo "Loading SaeOS initramfs..."\n'
    printf '        if module --nounzip "${saeos_initramfs_device}%s/initramfs.cpio"; then\n' "$payload_path"
    printf '%s\n' '            echo "Starting SaeOS..."' '            boot' \
        '        else' '            echo "SaeOS boot stopped. Could not load the initramfs."' \
        '            halt --no-apm' '        fi' '    fi' '}'
} > "$work/grub.cfg"
grub-script-check "$work/grub.cfg"

grub_dir="$root/boot/grub"
if [[ ! -d "$grub_dir" ]]; then
    grub_tool=$(readlink -f "$(command -v grub-mknetdir)")
    grub_pc_dir=${GRUB_PC_DIR:-$(dirname "$grub_tool")/../lib/grub/i386-pc}
    if [[ ! -f "$grub_pc_dir/pxeboot.img" ]]; then
        echo "netboot: no GRUB i386-pc PXE files in $grub_pc_dir (set GRUB_PC_DIR)" >&2
        exit 1
    fi
    grub-mknetdir --net-directory="$work" --subdir=/boot/grub -d "$grub_pc_dir" >/dev/null
    mkdir -p -- "$root/boot"
    mv -T -- "$work/boot/grub" "$grub_dir"
fi
if [[ ! -s "$grub_dir/i386-pc/core.0" ]]; then
    echo "netboot: incomplete GRUB tree in $grub_dir (use a fresh NETBOOT_ROOT)" >&2
    exit 1
fi

mkdir -p -- "$root/saeos"
if [[ ! -d "$root$payload_path" ]]; then
    mv -T -- "$work/payload" "$root$payload_path"
fi
# A boot that already fetched the old config will still find its payload.
mv -fT -- "$work/grub.cfg" "$grub_dir/grub.cfg"
printf 'netboot: published %s in %s\n' "$payload_id" "$root"
