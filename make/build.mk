# Only the default build selects a firmware implicitly.
ifneq ($(filter all,$(or $(MAKECMDGOALS),all)),)
$(call check-choice,BOOT,bios uefi)
endif

all: $(BOOT) $(INITRAMFS_TARGET)

bios uefi: olddefconfig
	$(call build-kernel,$@,dev)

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
