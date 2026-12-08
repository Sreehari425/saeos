#!/usr/bin/env bash
# Build the loader that a proxy-DHCP server offers to BIOS PXE clients.
set -euo pipefail

root=$1
server_ip=$2
http_port=${3:-}
bootfile="boot/grub/i386-pc/saeos-$server_ip.0"

if ! grub_tool=$(command -v grub-mkimage); then
    echo 'netboot: grub-mkimage not found (run inside nix develop)' >&2
    exit 1
fi
grub_pc_dir=${GRUB_PC_DIR:-$(dirname "$(readlink -f "$grub_tool")")/../lib/grub/i386-pc}
work=$(mktemp -d -- "$root/.loader.XXXXXX")
trap 'rm -rf -- "$work"' EXIT

# Some PXE ROMs give GRUB the router's DHCP reply instead of the proxy's
# boot-server reply. Set the address before GRUB tries to load normal.mod.
device="(tftp,$server_ip)"
printf '%s\n' "set net_default_server=$server_ip" "set root=$device" \
    "set prefix=$device/boot/grub" > "$work/early.cfg"
modules=(pxe tftp multiboot echo halt)
if [[ -n "$http_port" ]]; then
    printf 'set saeos_initramfs_device=(http,%s:%s)\n' "$server_ip" "$http_port" >> "$work/early.cfg"
    modules+=(http)
fi
# Embed Multiboot and its dependencies to avoid another round of TFTP requests.
"$grub_tool" -d "$grub_pc_dir" -O i386-pc-pxe -p /boot/grub \
    -c "$work/early.cfg" -o "$work/boot.0" "${modules[@]}"
mv -fT -- "$work/boot.0" "$root/$bootfile"
printf '%s\n' "$bootfile"
