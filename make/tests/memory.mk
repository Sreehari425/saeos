host-test:
	python3 scripts/test_ssh_probe.py
	python3 -m unittest scripts/test_process_bench.py
	python3 scripts/crypto-extra-vectors.py --check
	python3 scripts/crypto-vectors.py --check
	cargo test -p saeos-crypto
	cargo test -p host-tests
	cargo test -p mkinitramfs
	cargo test -p saeos-c-api-core
	cargo test -p mkheaders

mm-test: host-test

# One scope per target. The verify target runs the entire suite in that scope.
VERIFY_MEMORY_MAX ?= 8G
ifneq ($(VERIFY_MEMORY_MAX),off)
VERIFY_SCOPE = systemd-run --user --scope --quiet \
	--property="MemoryMax=$(VERIFY_MEMORY_MAX)" --property=MemorySwapMax=0 --
endif

kani kani-mapping kani-buddy lean-check verus-check verify:
	$(VERIFY_SCOPE) sh ./scripts/run-verification.sh $@

# The host tests under Miri, which checks for undefined behaviour the
# normal tests cannot see.
miri:
	cargo miri test -p saeos-crypto --lib
	cargo miri test -p host-tests -- --skip aead_maximum_records --skip aead_ancillary_deterministic --skip aead_global_storage

# Host tests plus every QEMU test on both boot paths; each run ends with the
# kernel's own verdict through isa-debug-exit.
mm-stress: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),boot-test,mm-stress,mm-allocator-stats,paging-debug
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) CMDLINE='$(TEST_CMDLINE)' ./scripts/run-mm-stress.sh $(BIOS_TEST_IMAGE) -m 16G $(PCI_TEST_DEVICES)

mm-stress-uefi: initramfs-test
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),boot-test,mm-stress,mm-allocator-stats,paging-debug
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) CMDLINE='$(TEST_CMDLINE)' ./scripts/run-mm-stress.sh $(UEFI_TEST_IMAGE) -m 16G $(PCI_TEST_DEVICES)
