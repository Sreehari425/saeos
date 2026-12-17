gdb:
ifeq ($(BOOT),bios)
	gdb -x scripts/gdbinit target/$(BIOS_TARGET)/debug/$(KERNEL)
else
	gdb -x scripts/gdbinit-uefi
endif

# Resolve the backtrace in a saved log: make symbolize LOG=crash.log
symbolize:
	./scripts/symbolize.sh $(LOG)
