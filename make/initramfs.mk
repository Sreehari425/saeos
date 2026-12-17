# The normal image must never carry the test fixtures.
initramfs: userspace
	$(MKINITRAMFS) build initramfs.toml -o $(INITRAMFS_BASE_IMAGE)
	@if $(MKINITRAMFS) list $(INITRAMFS_BASE_IMAGE) | grep -q ' /test/'; then \
		echo "initramfs: $(INITRAMFS_BASE_IMAGE) contains /test" >&2; exit 1; fi

initramfs-test: userspace
	./scripts/make-test-tone.py target/test-tone.wav
	./scripts/make-test-clip.py target
	$(MKINITRAMFS) build initramfs.toml -o $(INITRAMFS_TEST_IMAGE) --test-fixtures

ssh-dev-image: $(INITRAMFS_TARGET)
	python3 ./scripts/ssh_image.py "$(INITRAMFS_IMAGE)" "$(SSH_DEV_DIR)"

prep-sshd: $(INITRAMFS_TARGET)
	python3 ./scripts/ssh_image.py --set-password "$(INITRAMFS_IMAGE)" "$(SSH_DEV_DIR)"

initramfs-dev: userspace dynamic-sdk native-toolchain dev-tools make-port openssl-userspace openssl-ca bash-port bash-build-tools coreutils-source gnu-utils-source doas-port
	python3 scripts/openssl-image.py --dev
	$(MKINITRAMFS) build target/dev-image.toml -o $(DEV_INITRAMFS_BASE_IMAGE)

initramfs-gnu: userspace dynamic-sdk coreutils-port gnu-utils-port doas-port
	python3 scripts/gnu-coreutils-image.py -o target/initramfs-gnu.toml
	$(MKINITRAMFS) build target/initramfs-gnu.toml -o $(INITRAMFS_GNU_IMAGE)
	@if $(MKINITRAMFS) list $(INITRAMFS_GNU_IMAGE) | grep -q ' /test/'; then \
		echo "initramfs: $(INITRAMFS_GNU_IMAGE) contains /test" >&2; exit 1; fi

initramfs-dev-gnu: initramfs-dev coreutils-port gnu-utils-port doas-port
	python3 scripts/gnu-coreutils-image.py --dev -o target/dev-gnu-image.toml
	$(MKINITRAMFS) build target/dev-gnu-image.toml -o $(DEV_INITRAMFS_GNU_IMAGE)
