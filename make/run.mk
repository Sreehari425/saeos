run-sshd:
	$(MAKE) run-debug SSHD=true

ifeq ($(GNU_CORE_UTILS_ENABLED),)
run: olddefconfig $(DISK_DEP)
	CMDLINE='$(CMDLINE)' nix run path:.#bios -- -m $(RUN_MEM) $(ACCEL_ARGS) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)

run-uefi: olddefconfig $(DISK_DEP)
	CMDLINE='$(CMDLINE)' nix run path:.#uefi -- -m $(RUN_MEM) $(ACCEL_ARGS) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)
else
run: olddefconfig initramfs-gnu $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS)
	INITRAMFS=$(INITRAMFS_GNU_IMAGE) CMDLINE='$(CMDLINE)' ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) -m $(RUN_MEM) $(ACCEL_ARGS) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)

run-uefi: olddefconfig initramfs-gnu $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS)
	INITRAMFS=$(INITRAMFS_GNU_IMAGE) CMDLINE='$(CMDLINE)' ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi -m $(RUN_MEM) $(ACCEL_ARGS) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)
endif

run-debug: olddefconfig $(DEBUG_INITRAMFS) $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS)
	$(DEBUG_BOOT_ENV) $(DEBUG_RUNNER) ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) -m $(RUN_MEM) $(ACCEL_ARGS) $(DEBUG_CPU) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)

run-uefi-debug: olddefconfig $(DEBUG_INITRAMFS) $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS)
	$(DEBUG_BOOT_ENV) $(DEBUG_RUNNER) ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi -m $(RUN_MEM) $(ACCEL_ARGS) $(DEBUG_CPU) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)

# Start a shared root shell so every framebuffer can be opened immediately.
GPU_DISPLAY ?= sdl,gl=core
GPU_DEV_FEATURES := virtio-gpu-virgl,bochs-vbe,procfs,serial,keyboard
GPU_DEV_BOOT_ENV = INITRAMFS=$(INITRAMFS_IMAGE) CMDLINE='saeos.tty=shared init=/bin/sh $(CMDLINE)'
GPU_DEV_ARGS = -m $(RUN_MEM) $(ACCEL_ARGS) -display '$(GPU_DISPLAY)' $(VIRGL_GPU) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)

dev-gpu: olddefconfig initramfs $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS) --features $(GPU_DEV_FEATURES),framebuffer
	$(GPU_DEV_BOOT_ENV) ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(GPU_DEV_ARGS)

dev-gpu-bios: olddefconfig initramfs $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS) --features $(GPU_DEV_FEATURES),vga-text
	$(GPU_DEV_BOOT_ENV) ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) $(GPU_DEV_ARGS)

DEV_RUN_MEM = $(if $(filter file,$(origin RUN_MEM)),4G,$(RUN_MEM))
DEV_NET ?= -nic user,model=e1000
DEV_RNG ?= -object rng-random,id=devrng,filename=/dev/urandom -device virtio-rng-pci,rng=devrng,disable-legacy=on

run-dev: olddefconfig $(DEV_INITRAMFS_TARGET) $(DISK_DEP)
	cargo build -p $(KERNEL) --profile $(DEV_KERNEL_PROFILE) --target $(BIOS_TARGET) $(FEATURE_ARGS) --features e1000,rtc,virtio-rng,virtio-blk
	INITRAMFS=$(DEV_INITRAMFS_IMAGE) CMDLINE='$(CMDLINE)' ./scripts/runner-bios-x86_64.sh \
		target/$(BIOS_TARGET)/$(DEV_KERNEL_DIR)/$(KERNEL) -m $(DEV_RUN_MEM) $(ACCEL_ARGS) $(DEV_NET) $(DEV_RNG) $(DISK_ARGS) $(QEMU_ARGS)

run-dev-uefi: olddefconfig $(DEV_INITRAMFS_TARGET) $(DISK_DEP)
	cargo build -p $(KERNEL) --profile $(DEV_KERNEL_PROFILE) --target $(UEFI_TARGET) $(FEATURE_ARGS) --features e1000,rtc,virtio-rng,virtio-blk
	INITRAMFS=$(DEV_INITRAMFS_IMAGE) CMDLINE='$(CMDLINE)' ./scripts/runner-uefi-x86_64.sh \
		target/$(UEFI_TARGET)/$(DEV_KERNEL_DIR)/$(KERNEL).efi -m $(DEV_RUN_MEM) $(ACCEL_ARGS) $(DEV_NET) $(DEV_RNG) $(DISK_ARGS) $(QEMU_ARGS)
