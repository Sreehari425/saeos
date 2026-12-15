#!/usr/bin/env bash
# Called by make netboot-test with a private work directory and a user-test kernel.
set -euo pipefail

scripts=$(dirname "$0")
kernel=$1
initramfs=$2
work=$3
boot_type=$4
shift 4
root="$work/tftp"
http_port=
case $boot_type in
    bios) config="$root/boot/grub/grub.cfg" ;;
    uefi)
        config="$root/uefi/boot.ipxe"
        . "$scripts/find-ovmf.sh"
        mkdir -p -- "$root"
        coproc TEST_HTTP { exec python3 -u -m http.server 0 --bind 127.0.0.1 --directory "$root"; }
        http_pid=$!
        trap 'kill "$http_pid" 2>/dev/null || true; wait "$http_pid" 2>/dev/null || true' EXIT
        if ! IFS= read -r ready <&"${TEST_HTTP[0]}" || [[ ! "$ready" =~ port\ ([0-9]+) ]]; then
            echo 'netboot-test: could not start the HTTP server' >&2
            exit 1
        fi
        http_port=${BASH_REMATCH[1]}
        ;;
esac

boot() {
    local expected_cmdline=$1
    local expected_program=$2
    shift 2
    local expected firmware_args
    expected=$(printf '%s\n' "cmdline: $expected_cmdline" "hello from userspace \\($expected_program, pid 1\\)")
    if [[ "$boot_type" == uefi ]]; then
        expected+=$'\nStart PXE over IPv4\nBoot Mode: Modern 64-bit UEFI'
        # OVMF needs an entropy source to initialize its network stack under TCG.
        firmware_args=(-bios "$OVMF_PATH" -device virtio-rng-pci
                        -netdev "user,id=pxe,ipv6=off,tftp=$root,bootfile=$bootfile"
                        -device virtio-net-pci,netdev=pxe,romfile=,bootindex=1)
    else
        firmware_args=(-boot order=n -nic "user,model=e1000,tftp=$root,bootfile=$bootfile")
    fi
    QEMU_TEST_EXPECT=$expected "$scripts/run-qemu-test.sh" qemu-system-x86_64 \
        "$@" "${firmware_args[@]}" -m 1G -serial stdio -no-reboot
}

if [[ ${SWAY:-} == y ]]; then
    CMDLINE=loglevel=info "$scripts/make-netboot.sh" "$kernel" "$initramfs" "$root" uefi
    bootfile=$("$scripts/make-netboot-loader.sh" "$root" 10.0.2.2 "$http_port" uefi)
    python3 "$scripts/desktop-test.py" "$initramfs" gop-pxe "${GOP_SUITE:-sessions}" qemu-system-x86_64 \
        "$@" -bios "$OVMF_PATH" -device virtio-rng-pci,disable-legacy=on -smp 2 -vga std -serial stdio -no-reboot \
        -netdev "user,id=pxe,ipv6=off,tftp=$root,bootfile=$bootfile" \
        -device virtio-net-pci,id=net0,netdev=pxe,romfile=,bootindex=1
    exit
fi

first='init=/bin/hello loglevel=info'
second='init=/bin/hello-next loglevel=debug'
CMDLINE=$first "$scripts/make-netboot.sh" "$kernel" "$initramfs" "$root" "$boot_type"
bootfile=$("$scripts/make-netboot-loader.sh" "$root" 10.0.2.2 "$http_port" "$boot_type")
if [[ "$boot_type" == bios ]]; then
    # GRUB must load the kernel without fetching the Multiboot module or its dependencies.
    rm -- "$root/boot/grub/i386-pc/"{multiboot,elf,lsapm}.mod
fi
boot "$first" /bin/hello "$@"
CMDLINE=$second "$scripts/make-netboot.sh" "$kernel" "$work/next.cpio" "$root" "$boot_type"
boot "$second" /bin/hello-next "$@"

echo 'netboot-test: checking the last good publish after a rejected kernel'
cp -- "$config" "$work/last-good.cfg"
printf 'invalid kernel\n' > "$work/bad-kernel"
if CMDLINE=$first "$scripts/make-netboot.sh" "$work/bad-kernel" "$initramfs" "$root" "$boot_type"; then
    echo 'netboot-test: published an invalid kernel' >&2
    exit 1
fi
cmp -- "$work/last-good.cfg" "$config"
boot "$second" /bin/hello-next "$@"
echo "netboot-test: PASS ($boot_type)"
