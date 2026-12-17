.PHONY: crypto-test
# Crypto sockets are local and must work with the IPv4 stack compiled out.
crypto-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,crypto-user-api
	CMDLINE='init=/test/bin/usertest -- crypto' QEMU_TEST_TIMEOUT=90 QEMU_TEST_EXPECT='usertest: crypto PASS' $(USER_TEST_RUN) $(BIOS_TEST_IMAGE) -m 2G -smp 4 -cpu max -nic none
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) python3 ./scripts/crypto-init-test.py $(BIOS_TEST_IMAGE)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,crypto-user-api
	CMDLINE='init=/test/bin/usertest -- crypto' QEMU_TEST_TIMEOUT=90 QEMU_TEST_EXPECT='usertest: crypto PASS' $(USER_TEST_RUN) $(UEFI_TEST_IMAGE) -m 2G -smp 4 -cpu max -nic none
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) python3 ./scripts/crypto-init-test.py $(UEFI_TEST_IMAGE)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	CMDLINE='init=/test/bin/usertest -- crypto off' QEMU_TEST_TIMEOUT=45 QEMU_TEST_EXPECT='usertest: crypto disabled PASS' $(USER_TEST_RUN) $(BIOS_TEST_IMAGE) -m 2G -nic none
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	CMDLINE='init=/test/bin/usertest -- crypto off' QEMU_TEST_TIMEOUT=45 QEMU_TEST_EXPECT='usertest: crypto disabled PASS' $(USER_TEST_RUN) $(UEFI_TEST_IMAGE) -m 2G -nic none

.PHONY: crypto-host-test crypto-fuzz crypto-miri
crypto-host-test:
	python3 scripts/crypto-extra-vectors.py --check
	python3 scripts/crypto-vectors.py --check
	cargo test -p saeos-crypto
	cargo test -p host-tests crypto_tests
	cargo test -p host-tests aead_tests
	cargo test -p host-tests crypto::policy::tests
	cargo test -p host-tests sysctl_parse

# Bounded deterministic campaigns over production parsers and session transitions.
crypto-fuzz:
	cargo test -p host-tests aead_ancillary_deterministic_fuzz_and_operation_sequences
	cargo test -p host-tests deterministic_ -- --nocapture

.PHONY: crypto-linux-abi crypto-linux-abi-vm
crypto-linux-abi:
	python3 scripts/crypto-linux-abi.py

crypto-linux-abi-vm:
	python3 scripts/crypto-linux-vm.py $(if $(filter false,$(KVM)),--tcg)

# Large-buffer and long seeded campaigns run natively; interpret fault/ownership tests.
crypto-miri: aead-miri
	cargo miri test -p host-tests crypto_tests:: -- --skip resource_boundaries --skip deterministic_ --skip concurrent_sessions --skip concurrent_descriptor --skip maximum_request
	cargo miri test -p host-tests sysctl_parse

# AEAD ownership and no-plaintext-on-error paths under the interpreter.
.PHONY: aead-miri
aead-miri:
	cargo miri test -p saeos-crypto --lib
	cargo miri test -p saeos-crypto --test coverage secret_drop_wipes_owned_storage
	cargo miri test -p host-tests aead_syscall_all_receive_copy_faults_preserve_cached_output
	cargo miri test -p host-tests aead_authentication_failure_never_invokes_output_and_consumes_request

openssl-test: initramfs-openssl openssl-test-bin
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,user-test,e1000
	python3 scripts/openssl-test.py ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) $(if $(filter false,$(KVM)),--no-kvm,)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),rtc,user-test,e1000
	python3 scripts/openssl-test.py ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(if $(filter false,$(KVM)),--no-kvm,)
	$(MAKE) openssl-clock-test KVM=$(KVM)

.PHONY: openssl-test-bin openssl-clock-test
openssl-test-bin: openssl-port
	bash userspace/c-sdk/openssl/upstream-tests.sh $(C_SDK) $(C_PORTS)
	$(C_SDK)/saeos-cc -std=c11 -O2 -Wall -Wextra -Werror -I$(C_PORTS)/openssl/usr/include \
		userspace/c-sdk/openssl/test.c $(C_PORTS)/openssl/usr/lib/libssl.a $(C_PORTS)/openssl/usr/lib/libcrypto.a -o $(C_PORTS)/openssl-test
	./scripts/check-user-elf.sh $(C_PORTS)/openssl-test
	$(C_SDK)/saeos-cc -std=c11 -O2 -Wall -Wextra -Werror -I$(C_PORTS)/openssl/usr/include \
		userspace/c-sdk/openssl/entropy-test.c $(C_PORTS)/openssl/usr/lib/libcrypto.a \
		-Wl,--wrap=open,--wrap=read,--wrap=close -o $(C_PORTS)/entropy-test
	./scripts/check-user-elf.sh $(C_PORTS)/entropy-test
	$(C_SDK)/saeos-cc -std=c11 -O2 -Wall -Wextra -Werror userspace/c-sdk/openssl/network-test.c -o $(C_PORTS)/network-test
	./scripts/check-user-elf.sh $(C_PORTS)/network-test
	$(C_SDK)/saeos-cc -std=c11 -O2 -Wall -Wextra -Werror -I$(C_PORTS)/openssl/usr/include \
		userspace/c-sdk/openssl/allocation-test.c $(C_PORTS)/openssl/usr/lib/libssl.a $(C_PORTS)/openssl/usr/lib/libcrypto.a -o $(C_PORTS)/allocation-test
	./scripts/check-user-elf.sh $(C_PORTS)/allocation-test

openssl-clock-test: initramfs-openssl openssl-test-bin
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,e1000
	python3 scripts/openssl-test.py ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) --no-clock $(if $(filter false,$(KVM)),--no-kvm,)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,e1000
	python3 scripts/openssl-test.py ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi --no-clock $(if $(filter false,$(KVM)),--no-kvm,)

.PHONY: openssl-build-test
openssl-build-test: openssl-port openssl-ca
	python3 scripts/openssl-build-test.py
