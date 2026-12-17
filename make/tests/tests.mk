# Fixed feature sets for the automated QEMU tests, independent of .config.
TEST_FEATURES := serial,apic,apic-timer,pit,tsc,keyboard,ac97,hda,bochs-vbe,procfs,kernel-shell,iommu,smp,virtio-rng,virtio-blk
# The fewest features a kernel builds with (configs/tinyconfig.toml).
TINY_FEATURES := serial,vga-text
BIOS_TEST_FEATURES := $(TEST_FEATURES),vga-text
UEFI_TEST_FEATURES := $(TEST_FEATURES),framebuffer
# Keep PS/2 out of these builds so monitor keystrokes must travel through USB.
USB_KEYBOARD_FEATURES := $(subst $(COMMA)keyboard,,$(TEST_FEATURES)),usb-keyboard
USB_KEYBOARD_TARGET := target/usb-keyboard
USB_KEYBOARD_BIOS := $(USB_KEYBOARD_TARGET)/$(BIOS_TARGET)/debug/$(KERNEL)
USB_KEYBOARD_UEFI := $(USB_KEYBOARD_TARGET)/$(UEFI_TARGET)/debug/$(KERNEL).efi
USB_KEYBOARD_BUILD := cargo build -p $(KERNEL) --target-dir $(USB_KEYBOARD_TARGET)
# Enough RAM to exercise frames above 4 GiB.
TEST_MEM ?= 6G
# The tests boot the image with /test fixtures and check this marker.
TEST_CMDLINE := loglevel=info saeos.test=boot
QEMU_TEST := INITRAMFS=$(INITRAMFS_TEST_IMAGE) CMDLINE='$(TEST_CMDLINE)' ./scripts/run-qemu-test.sh
# Every QEMU test runs one of these (options after the kernel go to QEMU).
BIOS_TEST_IMAGE := ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) $(ACCEL_ARGS)
UEFI_TEST_IMAGE := ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(ACCEL_ARGS)
