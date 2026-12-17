.PHONY: run dev debug gdb
LAUNCH_GOALS := $(filter run dev debug,$(MAKECMDGOALS))
IMAGE ?= $(if $(filter dev,$(LAUNCH_GOALS)),dev,base)
BUILD ?= default

# Validate only explicit interactive requests. Other targets have their own machines.
check-choice = $(if $(and $(filter 1,$(words $($1))),$(filter $2,$($1))),,$(error $1 must be one of [$2], got '$($1)'))
ifneq ($(filter gdb,$(MAKECMDGOALS))$(LAUNCH_GOALS),)
$(call check-choice,BOOT,bios uefi)
endif
ifneq ($(LAUNCH_GOALS),)
$(call check-choice,LAUNCH_GOALS,run dev debug)
$(call check-choice,IMAGE,base dev gpu wayland sway openssl)
$(call check-choice,BUILD,default debug)
$(call check-choice,GPU,virtio virgl gop none)
$(call check-choice,NET,e1000 none)
$(call check-choice,RNG,true false)
$(call check-choice,SSHD,true false)
$(call check-choice,KVM,true false)
$(call check-choice,SOUND_CARD,ac97 hda)
ifeq ($(shell printf '%s\n' '$(subst ','"'"',$(SMP))' | grep -Ex '[1-9][0-9]*'),)
$(error SMP must be a positive integer)
endif
ifeq ($(shell printf '%s\n' '$(subst ','"'"',$(MEM))' | grep -Ex '[1-9][0-9]*[kKmMgGtTpPeE]?'),)
$(error MEM must be a positive QEMU memory size such as 2G)
endif
ifeq ($(GPU),gop)
$(call check-choice,BOOT,uefi)
endif
ifneq ($(filter wayland sway,$(IMAGE)),)
$(call check-choice,BOOT,uefi)
$(call check-choice,GPU,virtio virgl gop)
endif
ifneq ($(DEBUG_SSH),)
$(call check-choice,IMAGE,base)
$(call check-choice,NET,e1000)
endif
endif

IMAGE_TARGET_base = $(DEBUG_INITRAMFS)
IMAGE_TARGET_dev = $(DEV_INITRAMFS_TARGET)
IMAGE_TARGET_gpu = $(INITRAMFS_TARGET)
IMAGE_TARGET_wayland = initramfs-wayland
IMAGE_TARGET_sway = initramfs-sway
IMAGE_TARGET_openssl = initramfs-openssl
IMAGE_FILE_base = $(if $(DEBUG_SSH),$(SSH_DEV_DIR)/initramfs.cpio,$(INITRAMFS_IMAGE))
IMAGE_FILE_dev = $(DEV_INITRAMFS_IMAGE)
IMAGE_FILE_gpu = $(INITRAMFS_IMAGE)
IMAGE_FILE_wayland = $(C_PORTS)/initramfs-wayland.cpio
IMAGE_FILE_sway = $(DESKTOP_DIR)/initramfs-sway.cpio
IMAGE_FILE_openssl = target/initramfs-openssl.cpio
IMAGE_CMD_gpu = saeos.tty=shared init=/bin/sh
IMAGE_CMD_wayland = saeos.tty=shared XDG_RUNTIME_DIR=/run/user/0

LAUNCH_TARGET = $(if $(filter uefi,$(BOOT)),$(UEFI_TARGET),$(BIOS_TARGET))
LAUNCH_DEV = $(and $(filter dev,$(IMAGE)),$(filter-out debug,$(LAUNCH_GOALS)),$(filter default,$(BUILD)))
LAUNCH_DIR = $(if $(LAUNCH_DEV),$(DEV_KERNEL_DIR),debug)
LAUNCH_KERNEL = target/$(LAUNCH_TARGET)/$(LAUNCH_DIR)/$(KERNEL)$(if $(filter uefi,$(BOOT)),.efi)
# Nix packages include their own normal initramfs.
USE_NIX := $(and $(filter run,$(LAUNCH_GOALS)),$(filter base,$(IMAGE)),$(filter default,$(BUILD)),$(if $(DEBUG_SSH)$(GNU_CORE_UTILS_ENABLED),,yes))

run dev debug: olddefconfig $(if $(USE_NIX),,$(IMAGE_TARGET_$(IMAGE))) $(DISK_DEP)
	@set -e; features="$$($(RATCONF) features)"; \
	for driver in $(LAUNCH_DRIVERS); do \
		case ",$$features," in *,"$$driver",*) continue ;; \
			*,virtio-gpu-virgl,*) [ "$$driver" != virtio-gpu ] || continue ;; \
		esac; \
		echo "warning: $$driver disabled in .config (see make menuconfig)" >&2; \
	done
ifneq ($(USE_NIX),)
	CMDLINE='$(CMDLINE)' bash scripts/nix-launch.sh $(BOOT) $(LAUNCH_ARGS)
else
	cargo build -p $(KERNEL) $(if $(LAUNCH_DEV),--profile $(DEV_KERNEL_PROFILE)) --target $(LAUNCH_TARGET) $(FEATURE_ARGS)
	INITRAMFS='$(IMAGE_FILE_$(IMAGE))' CMDLINE='$(strip $(IMAGE_CMD_$(IMAGE)) $(DEBUG_CMDLINE))' \
		$(DEBUG_RUNNER) ./scripts/runner-$(BOOT)-x86_64.sh $(LAUNCH_KERNEL) $(LAUNCH_ARGS)
endif
