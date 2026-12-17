RATCONF := cargo run --quiet -p ratconf --
KERNEL := saeos
BIOS_TARGET := x86_64-unknown-none
UEFI_TARGET := x86_64-unknown-uefi
BOOT ?= uefi
check-choice = $(if $(and $(filter 1,$(words $($1))),$(filter $2,$($1))),,$(error $1 must be one of [$2], got '$($1)'))

# Fetch the selection once, after olddefconfig has finished. A Ratconf
# failure must never silently become a kernel with no configured features.
define read-features
$(eval FEATURES := $(shell $(RATCONF) features))$(if $(filter-out 0,$(.SHELLSTATUS)),$(error Cannot resolve kernel features))$(FEATURES)
endef
FEATURES = $(read-features)
FEATURE_ARGS = $(if $(FEATURES),--features $(FEATURES))

# Firmware names are also the public kernel targets.
kernel-target = $(if $(filter uefi,$1),$(UEFI_TARGET),$(BIOS_TARGET))
profile-dir = $(if $(filter dev,$1),debug,$1)
kernel-file = target/$(call kernel-target,$1)/$(call profile-dir,$2)/$(KERNEL)$(if $(filter uefi,$1),.efi)
build-kernel = cargo build -p $(KERNEL) --profile $2 --target $(call kernel-target,$1) $(FEATURE_ARGS)

# The initramfs (built from initramfs.toml) and kernel command line given to
# the run and debug targets: make run BOOT=bios BUILD=debug CMDLINE="loglevel=debug".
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
DEV_KERNEL_DIR = $(call profile-dir,$(DEV_KERNEL_PROFILE))
INITRAMFS_TEST_IMAGE := target/initramfs-test.cpio
CMDLINE ?=
SSH_DEV_DIR := target/ssh-dev
SSHD ?= false
DEBUG_SSH = $(or $(filter true,$(SSHD)),$(filter saeos.sshd=on,$(CMDLINE)))
DEBUG_CMDLINE = $(if $(DEBUG_SSH),$(if $(filter saeos.sshd=on,$(CMDLINE)),$(CMDLINE),saeos.sshd=on $(CMDLINE)),$(CMDLINE))
DEBUG_INITRAMFS = $(if $(DEBUG_SSH),ssh-dev-image,$(INITRAMFS_TARGET))
DEBUG_RUNNER = $(if $(DEBUG_SSH),bash ./scripts/run-qemu-ssh.sh)
DEBUG_CPU = $(if $(DEBUG_SSH),$(if $(filter -cpu,$(QEMU_ARGS)),,-cpu $(if $(filter true,$(KVM)),host,max)))

.PHONY: check-std-lock userspace initramfs initramfs-test all bios uefi asm asm-bios asm-uefi symbolize check menuconfig defconfig tinyconfig olddefconfig savedefconfig
.PHONY: net-test net-peer-test tcp-test prep-sshd ssh-dev-image ssh-test rng-test storage-test storage-bench mkdisk ensure-disk usb-keyboard-test usb-keyboard-iso
.PHONY: netboot netboot-serve netboot-test
.PHONY: fb-multi-test modeset-test gpu-modeset-test virtio-gpu-virgl-test
.PHONY: authors
.PHONY: headers_check headers_install clean distclean mrproper nix-gc fmt-check clippy host-test kani kani-mapping kani-buddy verus-check lean-check verify mm-test miri mm-stress mm-stress-uefi mm-guard-test fault-test panic-lock-test boot-test iommu-test vfio-test smp-test smp-stress user-test sound-test fb-test virtio-gpu-test badapple-test badapple-data iso iso-test test help
