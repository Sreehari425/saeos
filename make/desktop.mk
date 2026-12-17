# Split-console desktop images are opt-in. The serial console remains available
# to the test driver while tty1 and tty2 run independent foreground jobs.
DESKTOP_SRC := $(C_SDK_SRC)/desktop
DESKTOP_DIR := target/desktop
DESKTOP_QEMU := $(DEV_RNG) -smp 2 -vga std -nic none $(MULTI_GPU_A_DEVICE)
DESKTOP_FEATURES := rtc,virtio-gpu,gpm

.PHONY: desktop-probe desktop-kernels initramfs-rootless wayland-rootless-test
desktop-kernels:
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),$(DESKTOP_FEATURES)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),$(DESKTOP_FEATURES)

desktop-probe: dynamic-sdk
	mkdir -p $(DESKTOP_DIR)
	$(C_SDK)/saeos-cc -Wall -Werror $(DESKTOP_SRC)/probe.c -o $(DESKTOP_DIR)/probe

initramfs-rootless: initramfs-wayland desktop-probe
	python3 $(DESKTOP_SRC)/image.py $(C_PORTS)/initramfs-wayland.cpio $(DESKTOP_DIR)/rootless.cpio --no-groups

DESKTOP_LLVM = SAEOS_CLANG=$(SAEOS_CLANG) SAEOS_AR=$(SAEOS_AR) bash $(C_SDK_SRC)/llvm/build.sh $(C_SDK) $(C_PORTS)/distfiles $(DESKTOP_DIR)/llvm

.PHONY: sway-fetch sway-ports initramfs-sway initramfs-sway-test dev-sway
sway-fetch: wayland-fetch
	bash $(DESKTOP_SRC)/fetch.sh $(DESKTOP_DIR)
	$(DESKTOP_LLVM) fetch

sway-ports: sway-fetch wayland-ports
	$(DESKTOP_LLVM) desktop
	SAEOS_CLANG=$(SAEOS_CLANG) bash $(DESKTOP_SRC)/build.sh $(C_SDK) $(C_PORTS) $(DESKTOP_DIR)

initramfs-sway: initramfs-wayland sway-ports
	python3 $(DESKTOP_SRC)/image.py $(C_PORTS)/initramfs-wayland.cpio $(DESKTOP_DIR)/initramfs-sway.cpio --sway

initramfs-sway-test: initramfs-wayland sway-ports desktop-probe
	python3 $(DESKTOP_SRC)/image.py $(C_PORTS)/initramfs-wayland.cpio $(DESKTOP_DIR)/sway.cpio --sway --no-groups

dev-sway: olddefconfig initramfs-sway desktop-kernels
	INITRAMFS=$(DESKTOP_DIR)/initramfs-sway.cpio CMDLINE='' $(UEFI_TEST_IMAGE) -m 2G -display gtk $(DESKTOP_QEMU) $(QEMU_ARGS)
