.DEFAULT_GOAL := all

include make/common.mk
include make/qemu.mk
include make/disk.mk
include make/config.mk
include make/build.mk
include make/userspace.mk
include make/tests/tests.mk
include make/initramfs.mk
include make/run.mk
include make/debug.mk
include make/tools.mk
include make/tests/memory.mk
include make/tests/kernel.mk
include make/tests/userspace.mk
include make/tests/network.mk
include make/tests/storage.mk
include make/tests/graphics.mk
include make/netboot.mk
include make/ports.mk
include make/tests/crypto.mk
include make/desktop.mk
include make/tests/desktop.mk
include make/clean.mk
include make/help.mk
