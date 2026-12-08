#!/usr/bin/env bash
# Prepare the loader that a proxy-DHCP server offers to PXE clients.
set -euo pipefail

root=$1
server_ip=$2
http_port=${3:-}
boot_type=${4:-bios}

work=$(mktemp -d -- "$root/.loader.XXXXXX")
trap 'rm -rf -- "$work"' EXIT

if [[ "$boot_type" == uefi ]]; then
    if [[ -z "$http_port" ]]; then
        echo 'netboot: UEFI needs an HTTP port' >&2
        exit 2
    fi
    archive=${NETBOOT_IPXE_ARCHIVE:-target/downloads/ipxeboot-v2.0.0.tar.gz}
    checksum=01a526d4cc791fc30362259c609d6c506cc64a7bdff51b9a5eb788354e17eee1
    if [[ ! -f "$archive" ]]; then
        mkdir -p -- "$(dirname "$archive")"
        download=$(mktemp -- "$archive.XXXXXX")
        trap 'rm -rf -- "$work"; rm -f -- "$download"' EXIT
        curl --fail --silent --show-error --location --retry 2 --output "$download" \
            https://github.com/ipxe/ipxe/releases/download/v2.0.0/ipxeboot.tar.gz
        printf '%s  %s\n' "$checksum" "$download" | sha256sum --check --quiet
        mv -fT -- "$download" "$archive"
    fi
    if ! printf '%s  %s\n' "$checksum" "$archive" | sha256sum --check --status; then
        echo "netboot: iPXE v2.0.0 archive checksum mismatch: $archive" >&2
        exit 1
    fi

    ipxe_efi=${NETBOOT_IPXE_EFI:-ipxe-legacy.efi}
    case $ipxe_efi in
        ipxe-legacy.efi|ipxe.efi|snponly.efi) ;;
        *)
            echo "netboot: NETBOOT_IPXE_EFI must be ipxe-legacy.efi, ipxe.efi, or snponly.efi (got '$ipxe_efi')" >&2
            exit 2
            ;;
    esac

    boot_dir="uefi/$server_ip-$http_port"
    # ipxe-legacy.efi includes native PCI NIC drivers (e.g. Realtek rtl8168,
    # avoiding stalls in older UEFI SNP drivers) with SNP fallback, without
    # iPXE's native USB HCD drivers taking over firmware USB controllers.
    tar -xOzf "$archive" "ipxeboot/x86_64/$ipxe_efi" > "$work/$ipxe_efi"
    cat > "$work/autoexec.ipxe" <<EOF
#!ipxe
ifopen net0 ||
iflinkwait --timeout 10000 net0 ||
isset \${net0/ip} || dhcp || goto failed
chain http://$server_ip:$http_port/uefi/boot.ipxe || dhcp && chain http://$server_ip:$http_port/uefi/boot.ipxe || goto failed
exit
:failed
echo SaeOS boot stopped. Could not start the UEFI network boot.
exit 1
EOF
    mkdir -p -- "$root/$boot_dir"
    mv -fT -- "$work/autoexec.ipxe" "$root/$boot_dir/autoexec.ipxe"
    mv -fT -- "$work/$ipxe_efi" "$root/$boot_dir/$ipxe_efi"
    printf '%s\n' "$boot_dir/$ipxe_efi"
    exit
fi

bootfile="boot/grub/i386-pc/saeos-$server_ip.0"

if ! grub_tool=$(command -v grub-mkimage); then
    echo 'netboot: grub-mkimage not found (run inside nix develop)' >&2
    exit 1
fi
grub_pc_dir=${GRUB_PC_DIR:-$(dirname "$(readlink -f "$grub_tool")")/../lib/grub/i386-pc}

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
