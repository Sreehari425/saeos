# Userspace in ring 3: the test initramfs's usertest runs as init (PID 1)
# and its exit status is the verdict (saeos.test.exit, default 0). Then a
# user program that faults must be killed while the kernel survives, and a
# missing init must give the "No working init found" panic. The log markers
# matter as much as the exit status: if the syscall path itself broke, a
# failing program's exit(code) could arrive as exit(0).
USER_TEST_RUN = INITRAMFS=$(INITRAMFS_TEST_IMAGE) ./scripts/run-qemu-test.sh
user-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	$(call user_tests,$(BIOS_TEST_IMAGE))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	$(call user_tests,$(UEFI_TEST_IMAGE))

define user_tests
	CMDLINE='init=/test/bin/usertest' QEMU_TEST_EXPECT="$$(printf 'usertest: direction flag kept across interrupts\nusertest: PASS\nuser-mode preemptions: [1-9]')" $(USER_TEST_RUN) $(1) -m 2G
	CMDLINE='init=/test/bin/usertest saeos.test.exit=sig11 -- crash' QEMU_TEST_EXPECT="killed by SIGSEGV: PAGE FAULT at 0x0" $(USER_TEST_RUN) $(1) -m 2G
	CMDLINE='init=/test/bin/usertest saeos.test.exit=sig4 -- ud' QEMU_TEST_EXPECT="killed by SIGILL" $(USER_TEST_RUN) $(1) -m 2G
	CMDLINE='init=/missing saeos.test=no-init' QEMU_TEST_EXPECT="Requested init /missing failed \(error -2\)" $(USER_TEST_RUN) $(1) -m 2G
	CMDLINE='saeos.tty=shared init=/test/bin/usertest -- tty' $(TTY_INPUT) QEMU_TEST_KEYS='$(TTY_KEYS)' QEMU_TEST_EXPECT="usertest: tty PASS" $(USER_TEST_RUN) $(1) -m 2G
	CMDLINE='saeos.tty=shared init=/test/bin/usertest -- tty' $(TTY_INPUT) QEMU_TEST_SERIAL='$(TTY_SERIAL)' QEMU_TEST_EXPECT="usertest: tty PASS" $(USER_TEST_RUN) $(1) -m 2G
	CMDLINE='init=/test/bin/usertest -- shell' QEMU_TEST_EXPECT="usertest: shell PASS" $(USER_TEST_RUN) $(1) -m 2G
	CMDLINE='init=/test/bin/usertest -- pty' QEMU_TEST_EXPECT="usertest: pty PASS" $(USER_TEST_RUN) $(1) -m 2G
	CMDLINE='init=/test/bin/usertest -- terminal-io' QEMU_TEST_EXPECT="usertest: terminal-io PASS" $(USER_TEST_RUN) $(1) -m 2G
	CMDLINE='saeos.tty=shared init=/bin/sh saeos.test.exit=5' QEMU_TEST_INPUT_AFTER='saeos:/$$ ' QEMU_TEST_KEYS='$(SHELL_KEYS)' QEMU_TEST_EXPECT="$$(printf '^typed-ok$$\n^/etc$$')" $(USER_TEST_RUN) $(1) -m 2G
	python3 ./scripts/account-test.py $(INITRAMFS_TEST_IMAGE) $(1)
endef

usb-keyboard-test: initramfs-test
	$(USB_KEYBOARD_BUILD) --target $(BIOS_TARGET) --features $(USB_KEYBOARD_FEATURES),vga-text
	python3 ./scripts/account-test.py --usb-keyboard $(INITRAMFS_TEST_IMAGE) ./scripts/runner-bios-x86_64.sh $(USB_KEYBOARD_BIOS) $(ACCEL_ARGS)
	$(USB_KEYBOARD_BUILD) --target $(UEFI_TARGET) --features $(USB_KEYBOARD_FEATURES),framebuffer
	python3 ./scripts/account-test.py --usb-keyboard $(INITRAMFS_TEST_IMAGE) ./scripts/runner-uefi-x86_64.sh $(USB_KEYBOARD_UEFI) $(ACCEL_ARGS)
