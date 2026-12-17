.PHONY: run dev debug gdb
LAUNCH_GOALS := $(filter run dev debug,$(MAKECMDGOALS))
IMAGE ?= $(if $(filter dev,$(LAUNCH_GOALS)),dev,base)
BUILD ?= default

# Validate only explicit interactive requests. Other targets have their own machines.
ifneq ($(filter gdb,$(MAKECMDGOALS))$(LAUNCH_GOALS),)
$(call check-choice,BOOT,bios uefi)
endif
ifneq ($(LAUNCH_GOALS),)
$(call check-choice,LAUNCH_GOALS,run dev debug)
$(call check-choice,IMAGE,base dev gpu wayland sway openssl)
$(call check-choice,BUILD,default debug)
$(call check-choice,SSHD,true false)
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

# Only the development image normally uses the optimized development
# profile. A debug launch or BUILD=debug always selects Cargo's dev profile.
LAUNCH_DEV = $(and $(filter dev,$(IMAGE)),$(filter-out debug,$(LAUNCH_GOALS)),$(filter default,$(BUILD)))
LAUNCH_PROFILE = $(if $(LAUNCH_DEV),$(DEV_KERNEL_PROFILE),dev)
LAUNCH_KERNEL = $(call kernel-file,$(BOOT),$(LAUNCH_PROFILE))

LAUNCH_SELECTION = $(BOOT) $(LAUNCH_GOALS) $(IMAGE) $(if $(DEBUG_SSH),true,false) $(LAUNCH_KERNEL)

.PHONY: check-launch
check-launch:
	@$(LAUNCHER) check $(LAUNCH_SELECTION)

run dev debug: check-launch olddefconfig $(IMAGE_TARGET_$(IMAGE))
	$(call build-kernel,$(BOOT),$(LAUNCH_PROFILE))
	SAEOS_FEATURES='$(FEATURES)' INITRAMFS='$(IMAGE_FILE_$(IMAGE))' CMDLINE='$(strip $(IMAGE_CMD_$(IMAGE)) $(DEBUG_CMDLINE))' \
		$(LAUNCHER) make $(LAUNCH_SELECTION)
