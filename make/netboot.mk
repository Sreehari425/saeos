ISO_IMAGE := target/saeos.iso
iso: olddefconfig initramfs
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS)
	CMDLINE='$(CMDLINE)' ./scripts/make-iso.sh target/$(BIOS_TARGET)/debug/$(KERNEL) target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(INITRAMFS_IMAGE) $(ISO_IMAGE)

# Publish PXE files separately from the long-running LAN server.
BOOT_TYPE ?= bios
NETBOOT_ROOT ?= target/saeos-netboot
NETBOOT_HTTP_PORT ?= 8090
NETBOOT_IPXE_ARCHIVE ?= target/downloads/ipxeboot-v2.0.0.tar.gz
NETBOOT_IPXE_EFI ?= ipxe-legacy.efi
ifneq ($(filter netboot netboot-serve netboot-test,$(MAKECMDGOALS)),)
ifneq ($(BOOT_TYPE),bios)
ifneq ($(BOOT_TYPE),uefi)
$(error BOOT_TYPE must be bios or uefi, got '$(BOOT_TYPE)')
endif
endif
endif
ifeq ($(BOOT_TYPE),uefi)
NETBOOT_TARGET := $(UEFI_TARGET)
NETBOOT_KERNEL_SUFFIX := .efi
NETBOOT_TEST_FEATURES := $(UEFI_TEST_FEATURES)
else
NETBOOT_TARGET := $(BIOS_TARGET)
NETBOOT_KERNEL_SUFFIX :=
NETBOOT_TEST_FEATURES := $(BIOS_TEST_FEATURES)
endif
NETBOOT_INITRAMFS_TARGET := $(if $(IS_DEV_ENABLED),$(DEV_INITRAMFS_TARGET),$(INITRAMFS_TARGET))
NETBOOT_INITRAMFS_IMAGE := $(if $(IS_DEV_ENABLED),$(DEV_INITRAMFS_IMAGE),$(INITRAMFS_IMAGE))
ifeq ($(IS_DEV_ENABLED),)
NETBOOT_KERNEL := target/$(NETBOOT_TARGET)/debug/$(KERNEL)$(NETBOOT_KERNEL_SUFFIX)
NETBOOT_KERNEL_BUILD = cargo build -p $(KERNEL) --target $(NETBOOT_TARGET) $(FEATURE_ARGS)
else
NETBOOT_KERNEL := target/$(NETBOOT_TARGET)/$(DEV_KERNEL_DIR)/$(KERNEL)$(NETBOOT_KERNEL_SUFFIX)
NETBOOT_KERNEL_BUILD = cargo build -p $(KERNEL) --profile $(DEV_KERNEL_PROFILE) --target $(NETBOOT_TARGET) $(FEATURE_ARGS) --features e1000,rtc,virtio-rng,virtio-blk
endif
ifeq ($(SWAY),y)
ifneq ($(filter netboot netboot-serve netboot-test,$(MAKECMDGOALS)),)
ifneq ($(BOOT_TYPE),uefi)
$(error SWAY=y requires BOOT_TYPE=uefi for netboot)
endif
endif
NETBOOT_BASE := $(NETBOOT_INITRAMFS_IMAGE)
NETBOOT_INITRAMFS_IMAGE := target/desktop/netboot-sway.cpio
NETBOOT_KERNEL_BUILD += --features framebuffer,keyboard,usb-keyboard,usb-mouse,rtc,virtio-gpu
.PHONY: netboot-desktop-image
netboot: netboot-desktop-image
netboot-desktop-image: $(NETBOOT_INITRAMFS_TARGET) sway-ports
	$(MKINITRAMFS) build $(C_SDK_SRC)/wayland/wayland-initramfs.toml $(if $(or $(IS_DEV_ENABLED),$(GNU_CORE_UTILS_ENABLED)),,--add-manifest $(C_SDK_SRC)/wayland/wayland-runtime-base.toml) -o $(DESKTOP_DIR)/graphics.cpio
	cat $(NETBOOT_BASE) $(DESKTOP_DIR)/graphics.cpio > $(DESKTOP_DIR)/netboot-base.cpio
	python3 $(DESKTOP_SRC)/image.py $(DESKTOP_DIR)/netboot-base.cpio $(NETBOOT_INITRAMFS_IMAGE) --sway --preserve-accounts
endif
netboot: private export CMDLINE := $(CMDLINE)
netboot: olddefconfig $(NETBOOT_INITRAMFS_TARGET)
	$(NETBOOT_KERNEL_BUILD)
	./scripts/make-netboot.sh $(NETBOOT_KERNEL) $(NETBOOT_INITRAMFS_IMAGE) "$(NETBOOT_ROOT)" "$(BOOT_TYPE)"

netboot-serve: netboot
	NETBOOT_IPXE_ARCHIVE="$(NETBOOT_IPXE_ARCHIVE)" NETBOOT_IPXE_EFI="$(NETBOOT_IPXE_EFI)" ./scripts/serve-netboot.sh "$(NETBOOT_ROOT)" "$(NETBOOT_IFACE)" "$(NETBOOT_NETWORK)" "$(NETBOOT_MAC)" "$(NETBOOT_HTTP_PORT)" "$(BOOT_TYPE)"

# Physical USB keyboard validation image, independent of the saved configuration.
usb-keyboard-iso: initramfs
	$(USB_KEYBOARD_BUILD) --target $(BIOS_TARGET) --features $(USB_KEYBOARD_FEATURES),vga-text
	$(USB_KEYBOARD_BUILD) --target $(UEFI_TARGET) --features $(USB_KEYBOARD_FEATURES),framebuffer
	CMDLINE='$(CMDLINE)' ./scripts/make-iso.sh $(USB_KEYBOARD_BIOS) $(USB_KEYBOARD_UEFI) $(INITRAMFS_IMAGE) target/saeos-usb-keyboard.iso

# The ISO booted four ways: BIOS and UEFI, each from a CD and a USB stick.
# Its initramfs holds only hello (scripts/iso-test-initramfs.toml), which
# runs as init only if the kernel got both the initramfs and the command
# line.
ISO_TEST_IMAGE := target/saeos-test.iso
ISO_TEST_RUN = QEMU_TEST_EXPECT='hello from userspace \(/bin/hello, pid 1\)' ./scripts/run-qemu-test.sh ./scripts/runner-iso.sh $(ISO_TEST_IMAGE) $(ACCEL_ARGS) -m 2G
iso-test: userspace
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	$(MKINITRAMFS) build scripts/iso-test-initramfs.toml -o target/initramfs-iso-test.cpio
	CMDLINE='init=/bin/hello' ./scripts/make-iso.sh target/$(BIOS_TARGET)/debug/$(KERNEL) target/$(UEFI_TARGET)/debug/$(KERNEL).efi target/initramfs-iso-test.cpio $(ISO_TEST_IMAGE)
	ISO_FIRMWARE=bios ISO_MEDIUM=cdrom $(ISO_TEST_RUN)
	ISO_FIRMWARE=bios ISO_MEDIUM=usb $(ISO_TEST_RUN)
	ISO_FIRMWARE=uefi ISO_MEDIUM=cdrom $(ISO_TEST_RUN)
	ISO_FIRMWARE=uefi ISO_MEDIUM=usb $(ISO_TEST_RUN)

ifeq ($(SWAY),y)
netboot-test: initramfs-sway-test gop-kernel netboot-desktop-image
	@set -eu; work=$$(mktemp -d "$(abspath target)/gop-netboot.XXXXXX"); \
	trap 'rm -rf -- "$$work"' EXIT; \
	export SWAY=y NETBOOT_IPXE_ARCHIVE="$(NETBOOT_IPXE_ARCHIVE)" NETBOOT_IPXE_EFI="$(NETBOOT_IPXE_EFI)"; \
	GOP_SUITE=published ./scripts/test-netboot.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(NETBOOT_INITRAMFS_IMAGE) "$$work" uefi $(ACCEL_ARGS); \
	GOP_SUITE=sessions ./scripts/test-netboot.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(DESKTOP_DIR)/sway.cpio "$$work" uefi $(ACCEL_ARGS)
else
netboot-test: userspace
	cargo build -p $(KERNEL) --target $(NETBOOT_TARGET) --features $(NETBOOT_TEST_FEATURES),user-test
	@set -eu; \
	work=$$(mktemp -d "$(abspath target)/saeos-netboot-test.XXXXXX"); \
	trap 'rm -rf -- "$$work"' EXIT; \
	$(MKINITRAMFS) build scripts/iso-test-initramfs.toml -o "$$work/initramfs.cpio"; \
	cp target/x86_64-saeos/release/hello "$$work/hello"; \
	printf '%s\n' '[[file]]' 'source = "hello"' 'target = "/bin/hello-next"' 'mode = 0o755' > "$$work/next.toml"; \
	$(MKINITRAMFS) build "$$work/next.toml" -o "$$work/next.cpio"; \
	NETBOOT_IPXE_ARCHIVE="$(NETBOOT_IPXE_ARCHIVE)" NETBOOT_IPXE_EFI="$(NETBOOT_IPXE_EFI)" ./scripts/test-netboot.sh $(NETBOOT_KERNEL) "$$work/initramfs.cpio" "$$work" "$(BOOT_TYPE)" $(ACCEL_ARGS)

endif

# The interactive shell as init, typed at: "echo typed-ok", "cd /etc",
# "pwd", "exit 5" (the exit status is the verdict).
SHELL_KEYS := e c h o spc t y p e d minus o k ret c d spc slash e t c ret p w d ret e x i t spc 5 ret

# Console input, typed once usertest is reading: "hello tty", Enter,
# "abx", Backspace, "c", Enter, Ctrl-D; on the PS/2 keyboard, then on the
# serial port (CR for Enter, DEL for Backspace, as a terminal sends).
TTY_INPUT := QEMU_TEST_INPUT_AFTER="usertest: tty ready"
TTY_KEYS := h e l l o spc t t y ret a b x backspace c ret ctrl-d
TTY_SERIAL := hello tty\rabx\x7fc\r\x04

# A task executes ud2: the #UD report must name it.
