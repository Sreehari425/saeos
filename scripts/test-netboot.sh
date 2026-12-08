#!/usr/bin/env bash
# Called by make netboot-test with a private work directory and a user-test kernel.
set -euo pipefail

scripts=$(dirname "$0")
kernel=$1
initramfs=$2
work=$3
shift 3
root="$work/tftp"
config="$root/boot/grub/grub.cfg"

boot() {
    local expected_cmdline=$1
    local expected_program=$2
    shift 2
    QEMU_TEST_EXPECT=$(printf '%s\n' "cmdline: $expected_cmdline" "hello from userspace \\($expected_program, pid 1\\)") \
        "$scripts/run-qemu-test.sh" qemu-system-x86_64 "$@" -m 1G -boot order=n \
        -nic "user,model=e1000,tftp=$root,bootfile=$bootfile" -serial stdio -no-reboot
}

first='init=/bin/hello loglevel=info'
second='init=/bin/hello-next loglevel=debug'
CMDLINE=$first "$scripts/make-netboot.sh" "$kernel" "$initramfs" "$root"
bootfile=$("$scripts/make-netboot-loader.sh" "$root" 10.0.2.2)
# GRUB must load the kernel without fetching the Multiboot module or its dependencies.
rm -- "$root/boot/grub/i386-pc/"{multiboot,elf,lsapm}.mod
boot "$first" /bin/hello "$@"
CMDLINE=$second "$scripts/make-netboot.sh" "$kernel" "$work/next.cpio" "$root"
boot "$second" /bin/hello-next "$@"

echo 'netboot-test: checking the last good publish after a rejected kernel'
cp -- "$config" "$work/last-good.cfg"
printf 'invalid kernel\n' > "$work/bad-kernel"
if CMDLINE=$first "$scripts/make-netboot.sh" "$work/bad-kernel" "$initramfs" "$root"; then
    echo 'netboot-test: published an invalid kernel' >&2
    exit 1
fi
cmp -- "$work/last-good.cfg" "$config"
boot "$second" /bin/hello-next "$@"
echo 'netboot-test: PASS'
