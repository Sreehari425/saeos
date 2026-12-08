# One rule per input mirrors the assembly invocations in kernel/build.rs.
NASM = /bin/nasm

.PHONY: all
.DELETE_ON_ERROR:
all: boot.o switch.o interrupt.o switch.obj interrupt.obj ap_trampoline.bin shell.ok

boot.o: boot.asm
	$(NASM) -f elf64 -o $@ $<
switch.o: switch.asm
	$(NASM) -f elf64 -o $@ $<
interrupt.o: interrupt.asm
	$(NASM) -f elf64 -o $@ $<
switch.obj: switch.asm
	$(NASM) -f win64 -o $@ $<
interrupt.obj: interrupt.asm
	$(NASM) -f win64 -o $@ $<
ap_trampoline.bin: ap_trampoline.asm
	$(NASM) -f bin -o $@ $<
shell.ok:
	> $@
