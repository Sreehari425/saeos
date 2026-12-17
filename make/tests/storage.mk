define storage_roundtrip
	rm -f target/storage-test.img
	truncate -s 64M target/storage-test.img
	mkfs.ext2 -F -b 4096 -q target/storage-test.img
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) CMDLINE='init=/test/bin/usertest -- storage-write /dev/vda' QEMU_TEST_TIMEOUT=60 QEMU_TEST_EXPECT='usertest: storage-write PASS' ./scripts/run-qemu-test.sh $(1) -m 2G -smp 4 -nic none -drive file=target/storage-test.img,format=raw,if=none,id=d0 -device virtio-blk-pci,drive=d0,disable-legacy=on,num-queues=4
	e2fsck -f -n target/storage-test.img
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) CMDLINE='init=/test/bin/usertest -- storage-verify /dev/vda' QEMU_TEST_TIMEOUT=60 QEMU_TEST_EXPECT='usertest: storage-verify PASS' ./scripts/run-qemu-test.sh $(1) -m 2G -smp 4 -nic none -drive file=target/storage-test.img,format=raw,if=none,id=d0 -device virtio-blk-pci,drive=d0,disable-legacy=on,num-queues=4
	e2fsck -f -n target/storage-test.img
	rm -f target/storage-test.img
endef

storage-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	$(call storage_roundtrip,$(BIOS_TEST_IMAGE))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	$(call storage_roundtrip,$(UEFI_TEST_IMAGE))

storage-bench: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	rm -f target/storage-bench.img
	truncate -s 128M target/storage-bench.img
	mkfs.ext2 -F -b 4096 -q target/storage-bench.img
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) CMDLINE='init=/test/bin/usertest -- storage-bench /dev/vda' QEMU_TEST_TIMEOUT=120 QEMU_TEST_EXPECT='usertest: storage-bench PASS' ./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 2G -smp 4 -nic none -drive file=target/storage-bench.img,format=raw,if=none,id=d0 -device virtio-blk-pci,drive=d0,disable-legacy=on
	e2fsck -f -n target/storage-bench.img
	rm -f target/storage-bench.img
