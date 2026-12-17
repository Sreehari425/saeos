RATCONF := cargo run --quiet -p ratconf --
KERNEL := saeos
BIOS_TARGET := x86_64-unknown-none
UEFI_TARGET := x86_64-unknown-uefi
FEATURES = $(shell if [ -f .config ]; then cargo run --quiet -p ratconf -- features 2>/dev/null; fi)
FEATURE_ARGS = $(if $(FEATURES),--features $(FEATURES),)

# The initramfs (built from initramfs.toml) and kernel command line given to
# the run and debug targets: make run-debug CMDLINE="loglevel=debug".
# Set GNU_CORE_UTILS=y to replace overlapping SaeOS Rust coreutils with
# dynamically linked GNU Coreutils 9.7 (including tty, stty, and stdbuf).
GNU_CORE_UTILS ?= n
GNU_CORE_UTILS_ENABLED := $(filter y yes true 1,$(GNU_CORE_UTILS))
IS_DEV ?= n
IS_DEV_ENABLED := $(filter y yes true 1,$(IS_DEV))
MKINITRAMFS := cargo run --quiet -p mkinitramfs --
INITRAMFS_BASE_IMAGE := target/initramfs.cpio
INITRAMFS_GNU_IMAGE := target/initramfs-gnu.cpio
INITRAMFS_IMAGE := $(if $(GNU_CORE_UTILS_ENABLED),$(INITRAMFS_GNU_IMAGE),$(INITRAMFS_BASE_IMAGE))
INITRAMFS_TARGET := $(if $(GNU_CORE_UTILS_ENABLED),initramfs-gnu,initramfs)
DEV_INITRAMFS_BASE_IMAGE := target/initramfs-dev.cpio
DEV_INITRAMFS_GNU_IMAGE := target/initramfs-dev-gnu.cpio
DEV_INITRAMFS_IMAGE := $(if $(GNU_CORE_UTILS_ENABLED),$(DEV_INITRAMFS_GNU_IMAGE),$(DEV_INITRAMFS_BASE_IMAGE))
DEV_INITRAMFS_TARGET := $(if $(GNU_CORE_UTILS_ENABLED),initramfs-dev-gnu,initramfs-dev)
DEV_KERNEL_PROFILE ?= dev-kernel
DEV_KERNEL_DIR = $(if $(filter dev,$(DEV_KERNEL_PROFILE)),debug,$(DEV_KERNEL_PROFILE))
INITRAMFS_TEST_IMAGE := target/initramfs-test.cpio
CMDLINE ?=
BOOT_ENV = INITRAMFS=$(INITRAMFS_IMAGE) CMDLINE='$(CMDLINE)'
SSH_DEV_DIR := target/ssh-dev
SSHD ?= false
DEBUG_SSH = $(or $(filter true,$(SSHD)),$(filter saeos.sshd=on,$(CMDLINE)))
DEBUG_CMDLINE = $(if $(DEBUG_SSH),$(if $(filter saeos.sshd=on,$(CMDLINE)),$(CMDLINE),saeos.sshd=on $(CMDLINE)),$(CMDLINE))
DEBUG_INITRAMFS = $(if $(DEBUG_SSH),ssh-dev-image,$(INITRAMFS_TARGET))
DEBUG_BOOT_ENV = INITRAMFS='$(if $(DEBUG_SSH),$(SSH_DEV_DIR)/initramfs.cpio,$(INITRAMFS_IMAGE))' CMDLINE='$(DEBUG_CMDLINE)'
DEBUG_RUNNER = $(if $(DEBUG_SSH),bash ./scripts/run-qemu-ssh.sh)
DEBUG_CPU = $(if $(DEBUG_SSH),$(if $(filter -cpu,$(QEMU_ARGS)),,-cpu $(if $(filter true,$(KVM)),host,max)))

.PHONY: check-std-lock userspace initramfs initramfs-test all bios uefi asm asm-bios asm-uefi run run-uefi run-debug run-uefi-debug debug debug-uefi gdb gdb-uefi symbolize check menuconfig defconfig tinyconfig olddefconfig savedefconfig
.PHONY: net-test net-peer-test tcp-test prep-sshd run-sshd ssh-dev-image ssh-test rng-test storage-test storage-bench mkdisk ensure-disk usb-keyboard-test usb-keyboard-iso
.PHONY: netboot netboot-serve netboot-test
.PHONY: fb-multi-test modeset-test gpu-modeset-test virtio-gpu-virgl-test
.PHONY: dev-gpu dev-gpu-bios
.PHONY: authors
.PHONY: headers_check headers_install clean distclean mrproper nix-gc fmt-check clippy host-test kani kani-mapping kani-buddy verus-check lean-check verify mm-test miri mm-stress mm-stress-uefi mm-guard-test fault-test panic-lock-test boot-test iommu-test vfio-test smp-test smp-stress user-test sound-test fb-test virtio-gpu-test badapple-test badapple-data iso iso-test test help
