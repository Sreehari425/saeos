check: olddefconfig check-std-lock
	cargo check -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS)
	cargo check -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS)
	cargo check -p ratconf
	$(RATCONF) check
	cargo check -p mkinitramfs
	cargo check -p saeos-c-api-core -p saeos-c-api-macros -p mkheaders
	cargo check -Zjson-target-spec -Zbuild-std=core,alloc --target $(USER_TARGET) -p libsaeos $(addprefix -p ,$(USER_PROGRAMS))
	cargo check -Zjson-target-spec -Zbuild-std=core,alloc --target $(USER_TARGET) -p libsaeos --features c-sdk

# The Nix build vendors the standard library's dependencies from this copy;
# refresh it with the toolchain: cp "$$(rustc --print sysroot)/lib/rustlib/src/rust/library/Cargo.lock" userspace/std-library.Cargo.lock
check-std-lock:
	@cmp -s userspace/std-library.Cargo.lock "$$(rustc --print sysroot)/lib/rustlib/src/rust/library/Cargo.lock" \
		|| { echo "userspace/std-library.Cargo.lock is stale for this toolchain" >&2; exit 1; }

# Kernel and userspace code built for the host and tested there
# (tools/host-tests), plus mkinitramfs, saeos-c-api-core, and mkheaders. `mm-test` is the old name.
fmt-check:
	cargo fmt --all -- --check

clippy: olddefconfig
	cargo clippy -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS) -- -D warnings
	cargo clippy -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS) -- -D warnings
	# The test builds compile code the configured build does not.
	cargo clippy -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),boot-test -- -D warnings
	cargo clippy -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test -- -D warnings
	# And what they leave out: the code behind every optional feature off.
	cargo clippy -p $(KERNEL) --target $(BIOS_TARGET) --features $(TINY_FEATURES) -- -D warnings
	cargo clippy -p $(KERNEL) --target $(UEFI_TARGET) --features $(TINY_FEATURES) -- -D warnings
	cargo clippy -p ratconf -- -D warnings
	cargo clippy -p mkinitramfs --all-targets -- -D warnings
	cargo clippy -p saeos-c-api-core -p saeos-c-api-macros -p mkheaders --all-targets -- -D warnings
	cargo clippy -Zjson-target-spec -Zbuild-std=core,alloc --target $(USER_TARGET) -p libsaeos $(addprefix -p ,$(USER_PROGRAMS)) -- -D warnings
	cargo clippy -Zjson-target-spec -Zbuild-std=core,alloc --target $(USER_TARGET) -p libsaeos --features c-sdk -- -D warnings

authors:
	@set -eu; \
	authors=$$(git log --no-merges --format='%aN' HEAD); \
	printf '%s\n' "$$authors" | LC_ALL=C sort -u > AUTHORS
