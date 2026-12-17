define run-desktop-suite
	python3 scripts/desktop-test.py $(DESKTOP_DIR)/$(1).cpio bios $(2) $(BIOS_TEST_IMAGE) $(DESKTOP_QEMU)
	python3 scripts/desktop-test.py $(DESKTOP_DIR)/$(1).cpio uefi $(2) $(UEFI_TEST_IMAGE) $(DESKTOP_QEMU)
endef

.PHONY: sway-test foot-test sway-session-test desktop-test
wayland-rootless-test: initramfs-rootless desktop-kernels
	$(call run-desktop-suite,rootless,tinywl)

sway-test foot-test sway-session-test: initramfs-sway-test desktop-kernels
	$(call run-desktop-suite,sway,$(if $(filter sway-session-test,$@),sessions,$(@:-test=)))

.PHONY: sway-login-test
sway-login-test: initramfs-sway desktop-kernels
	$(call run-desktop-suite,initramfs-sway,login)

.NOTPARALLEL: desktop-test
desktop-test: wayland-rootless-test sway-test foot-test sway-session-test sway-login-test

.PHONY: sway-bench
sway-bench: initramfs-sway-test desktop-kernels
	python3 scripts/desktop-test.py $(DESKTOP_DIR)/sway.cpio bench-1024 bench $(BIOS_TEST_IMAGE) $(DESKTOP_QEMU)
	python3 scripts/desktop-test.py $(DESKTOP_DIR)/sway.cpio bench-1920 bench $(BIOS_TEST_IMAGE) $(subst xres=1024,xres=1920,$(subst yres=768,yres=1080,$(DESKTOP_QEMU)))

GOP_QEMU := $(DEV_RNG) -smp 2 -vga std -nic none
.PHONY: gop-kernel dev-sway-gop sway-gop-test sway-gop-session-test sway-gop-bench desktop-gop-test
gop-kernel:
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),$(DESKTOP_FEATURES)

dev-sway-gop: initramfs-sway gop-kernel
	INITRAMFS=$(DESKTOP_DIR)/initramfs-sway.cpio CMDLINE='' $(UEFI_TEST_IMAGE) -m 2G -display gtk $(GOP_QEMU) $(QEMU_ARGS)

sway-gop-test sway-gop-session-test sway-gop-bench: initramfs-sway-test gop-kernel
	python3 scripts/desktop-test.py $(DESKTOP_DIR)/sway.cpio gop $(if $(filter sway-gop-bench,$@),bench,$(if $(filter sway-gop-test,$@),sway,sessions)) $(UEFI_TEST_IMAGE) $(GOP_QEMU)
	$(if $(filter sway-gop-test,$@),python3 scripts/desktop-test.py $(DESKTOP_DIR)/sway.cpio gop foot $(UEFI_TEST_IMAGE) $(GOP_QEMU))

.PHONY: gop-display-test
gop-display-test:
	mkdir -p $(DESKTOP_DIR)
	rustc --edition 2024 --test kernel/src/drivers/fb/gop_pixels.rs -o $(DESKTOP_DIR)/gop-display-test
	$(DESKTOP_DIR)/gop-display-test

desktop-gop-test: gop-display-test sway-gop-test sway-gop-session-test
	$(MAKE) netboot-test BOOT_TYPE=uefi SWAY=y
