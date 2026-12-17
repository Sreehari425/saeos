# Start QEMU halted with a GDB stub on :1234, then attach with `make gdb`
# (or `make gdb-uefi`) from a second terminal.
debug: olddefconfig $(INITRAMFS_TARGET) $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS)
	$(BOOT_ENV) ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) -s -S -no-shutdown -m $(RUN_MEM) $(ACCEL_ARGS) $(DISK_ARGS) $(QEMU_ARGS)

debug-uefi: olddefconfig $(INITRAMFS_TARGET) $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS)
	$(BOOT_ENV) ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi -s -S -no-shutdown -m $(RUN_MEM) $(ACCEL_ARGS) $(DISK_ARGS) $(QEMU_ARGS)

gdb:
	gdb -x scripts/gdbinit target/$(BIOS_TARGET)/debug/$(KERNEL)

gdb-uefi:
	gdb -x scripts/gdbinit-uefi

# Resolve the backtrace in a saved log: make symbolize LOG=crash.log
symbolize:
	./scripts/symbolize.sh $(LOG)
