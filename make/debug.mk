gdb:
ifeq ($(BOOT),bios)
	gdb -x scripts/gdbinit $(call kernel-file,bios,dev)
else
	gdb -x scripts/gdbinit-uefi
endif

# Resolve the backtrace in a saved log: make symbolize LOG=crash.log
symbolize:
	./scripts/symbolize.sh $(LOG)
