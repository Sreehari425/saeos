# Explicit firmware targets ignore BOOT. Validate implicit selection before
# using it to form a prerequisite name.
ifneq ($(filter all image install-image,$(or $(MAKECMDGOALS),all)),)
$(call check-choice,BOOT,bios uefi)
endif

all: image

bios uefi: olddefconfig
	$(call build-kernel,$@,dev)

.PHONY: image image-bios image-uefi install-image check-destdir
image: image-$(BOOT)

# Both firmware packages share one configured userspace build, even under -j.
BIOS_IMAGE_DIR := target/images/bios
UEFI_IMAGE_DIR := target/images/uefi
image-bios: bios $(INITRAMFS_TARGET)
	install -Dm644 $(call kernel-file,bios,dev) $(BIOS_IMAGE_DIR)/saeos.elf
	objcopy -O elf32-i386 $(BIOS_IMAGE_DIR)/saeos.elf $(BIOS_IMAGE_DIR)/saeos.bin
	install -Dm644 $(INITRAMFS_IMAGE) $(BIOS_IMAGE_DIR)/initramfs.cpio

image-uefi: uefi $(INITRAMFS_TARGET)
	install -Dm644 $(call kernel-file,uefi,dev) $(UEFI_IMAGE_DIR)/EFI/BOOT/BOOTX64.EFI
	install -Dm644 $(INITRAMFS_IMAGE) $(UEFI_IMAGE_DIR)/saeos/initramfs.cpio

# Install only the package manifest, never arbitrary files from the build tree.
IMAGE_FILES_bios := saeos.elf saeos.bin initramfs.cpio
IMAGE_FILES_uefi := EFI/BOOT/BOOTX64.EFI saeos/initramfs.cpio
check-destdir:
	@test -n "$$DESTDIR" && test "$$(realpath -m -- "$$DESTDIR")" != / || { \
		echo "install-image requires a non-root DESTDIR" >&2; exit 2; }

install-image: check-destdir image
	@set -eu; root=$$(realpath -m -- "$$DESTDIR"); \
	for file in $(IMAGE_FILES_$(BOOT)); do \
		if [ "$$(realpath -m -- "$$root/$$file")" != "$$root/$$file" ]; then \
			echo "install-image refuses symlink inside DESTDIR: $$file" >&2; exit 2; \
		fi; \
		install -Dm644 -T "target/images/$(BOOT)/$$file" "$$root/$$file"; \
	done

asm: asm-bios asm-uefi

asm-bios: olddefconfig
	cargo rustc -p $(KERNEL) \
		--target $(BIOS_TARGET) \
		$(FEATURE_ARGS) \
		-- \
		--emit=asm

asm-uefi: olddefconfig
	cargo rustc -p $(KERNEL) \
		--target $(UEFI_TARGET) \
		$(FEATURE_ARGS) \
		-- \
		--emit=asm
