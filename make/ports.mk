C_SDK := target/saeos-sdk
C_SDK_SRC := userspace/c-sdk
C_SDK_GUEST := $(C_SDK_SRC)/guest-sdk.toml
include userspace/c-sdk/dynamic.mk
C_PORTS := target/saeos-ports
SAEOS_CLANG ?= clang
SAEOS_AR ?= llvm-ar
SAEOS_NM ?= llvm-nm
MKHEADERS := cargo run --quiet -p mkheaders --

.PHONY: c-sdk c-sdk-test nasm-port make-port nasm-port-test make-port-test c-port-fixture
.PHONY: initramfs-dev run-dev run-dev-uefi native-toolchain dev-tools
headers_install:
	$(MKHEADERS) --output $(C_SDK)/include

headers_check: headers_install
	$(SAEOS_CLANG) -std=c11 -Wall -Wextra -Werror -nostdinc -isystem $(C_SDK)/include \
		-isystem "$$($(SAEOS_CLANG) -print-resource-dir)/include" -c -o /dev/null $(C_SDK_SRC)/headers-check.c

c-sdk: headers_install
	cargo rustc --release -Zjson-target-spec -Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem \
		--target $(USER_TARGET) --target-dir target/c-sdk-rust -p libsaeos --features c-sdk --lib --crate-type staticlib
	mkdir -p $(C_SDK)/lib
	install -m 755 $(C_SDK_SRC)/saeos-cc $(C_SDK)/saeos-cc
	cp userspace/user.ld $(C_SDK)/lib/user.ld
	SAEOS_CLANG=$(SAEOS_CLANG) $(C_SDK)/saeos-cc -c $(C_SDK_SRC)/crt1.S -o $(C_SDK)/lib/crt1.o
	SAEOS_CLANG=$(SAEOS_CLANG) $(C_SDK)/saeos-cc -O2 -c $(C_SDK_SRC)/strtold.c -o $(C_SDK)/lib/strtold.o
	cp target/c-sdk-rust/x86_64-saeos/release/liblibsaeos.a $(C_SDK)/lib/libc.a
	$(SAEOS_AR) r $(C_SDK)/lib/libc.a $(C_SDK)/lib/strtold.o
	for lib in m pthread dl rt util; do $(SAEOS_AR) crs $(C_SDK)/lib/lib$$lib.a; done
	$(MKHEADERS) --verify-archive $(C_SDK)/lib/libc.a --nm $(SAEOS_NM)

# Keep the mixed Rust/C build separate from normal userspace artifacts.
.PHONY: c-runtime-test
c-runtime-test:
	CARGO_TARGET_DIR=target/c-runtime-rust $(USER_BUILD) -p usertest --features c-runtime-test
	./scripts/check-user-elf.sh target/c-runtime-rust/x86_64-saeos/release/usertest
	$(MKINITRAMFS) build $(C_SDK_SRC)/runtime-initramfs.toml -o target/c-runtime-rust/initramfs.cpio
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	INITRAMFS=target/c-runtime-rust/initramfs.cpio CMDLINE='init=/test/runtime -- c-runtime' QEMU_TEST_EXPECT="$$(printf 'usertest: allocation failure rollback PASS\nusertest: C runtime PASS\nusertest: C exit handlers PASS')" \
		./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 1G -smp 4
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	INITRAMFS=target/c-runtime-rust/initramfs.cpio CMDLINE='init=/test/runtime -- c-runtime' QEMU_TEST_EXPECT="$$(printf 'usertest: allocation failure rollback PASS\nusertest: C runtime PASS\nusertest: C exit handlers PASS')" \
		./scripts/run-qemu-test.sh $(UEFI_TEST_IMAGE) -m 1G -smp 4

native-toolchain: c-sdk
	SAEOS_CLANG=$(SAEOS_CLANG) SAEOS_AR=$(SAEOS_AR) bash $(C_SDK_SRC)/llvm/build.sh $(C_SDK) $(C_PORTS)/distfiles target/native-toolchain

dev-tools:
	CARGO_TARGET_DIR=target/dev-tools $(USER_BUILD) -p coreutils --features native-dev --bin cc --bin tar --bin sha256sum
	@for tool in cc tar sha256sum; do ./scripts/check-user-elf.sh target/dev-tools/x86_64-saeos/release/$$tool || exit; done

# Keep the developer image intact. Append a small benchmark archive to a copy.
PROCESS_BENCH_INITRAMFS ?= $(DEV_INITRAMFS_IMAGE)
PROCESS_BENCH_MODE ?= full
PROCESS_BENCH_RUNS ?= 3
PROCESS_BENCH_SMP ?= 2
PROCESS_BENCH_DIR := target/process-bench
.PHONY: process-bench
process-bench: c-sdk
ifeq ($(PROCESS_BENCH_INITRAMFS),$(DEV_INITRAMFS_IMAGE))
	@test -s "$(PROCESS_BENCH_INITRAMFS)" || $(MAKE) initramfs-dev
endif
	mkdir -p $(PROCESS_BENCH_DIR)
	SAEOS_CLANG=$(SAEOS_CLANG) $(C_SDK)/saeos-cc -std=c11 -O2 -Wall -Wextra -Werror \
		$(C_SDK_SRC)/process-bench.c -o $(PROCESS_BENCH_DIR)/process-bench
	./scripts/check-user-elf.sh $(PROCESS_BENCH_DIR)/process-bench
	$(MKINITRAMFS) build $(C_SDK_SRC)/process-bench.toml -o $(PROCESS_BENCH_DIR)/overlay.cpio
	cargo build -p $(KERNEL) --profile $(DEV_KERNEL_PROFILE) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,user-test
	python3 scripts/process-bench.py --initramfs "$(PROCESS_BENCH_INITRAMFS)" \
		--overlay $(PROCESS_BENCH_DIR)/overlay.cpio --profile $(DEV_KERNEL_PROFILE) \
		--mode $(PROCESS_BENCH_MODE) --runs $(PROCESS_BENCH_RUNS) \
		./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/$(DEV_KERNEL_DIR)/$(KERNEL) \
		-- -m $(DEV_RUN_MEM) -smp $(PROCESS_BENCH_SMP) $(ACCEL_ARGS) -nic none $(QEMU_ARGS)

c-sdk-test: c-sdk headers_check
	mkdir -p $(C_SDK)/tests
	SAEOS_CLANG=$(SAEOS_CLANG) $(C_SDK)/saeos-cc -std=c11 -O2 -Wall -Wextra -Werror $(C_SDK_SRC)/smoke.c -o $(C_SDK)/tests/smoke
	SAEOS_CLANG=$(SAEOS_CLANG) $(C_SDK)/saeos-cc -std=c11 -O2 -Wall -Wextra -Werror $(C_SDK_SRC)/file-test.c -o $(C_SDK)/tests/file-test
	SAEOS_CLANG=$(SAEOS_CLANG) $(C_SDK)/saeos-cc -std=c11 -O2 -Wall -Wextra -Werror $(C_SDK_SRC)/process-test.c -o $(C_SDK)/tests/process-test
	./scripts/check-user-elf.sh $(C_SDK)/tests/smoke
	./scripts/check-user-elf.sh $(C_SDK)/tests/file-test
	./scripts/check-user-elf.sh $(C_SDK)/tests/process-test
	$(MKINITRAMFS) build $(C_SDK_SRC)/test-initramfs.toml --add-manifest $(C_SDK_GUEST) -o $(C_SDK)/tests/initramfs.cpio
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,user-test
	INITRAMFS=$(C_SDK)/tests/initramfs.cpio CMDLINE='init=/test/smoke -- sdk' QEMU_TEST_EXPECT='saeos C SDK: PASS' \
		./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 1G
	INITRAMFS=$(C_SDK)/tests/initramfs.cpio CMDLINE='init=/test/files' QEMU_TEST_EXPECT='saeos C files: PASS' \
		./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 1G
	INITRAMFS=$(C_SDK)/tests/initramfs.cpio CMDLINE='init=/test/process' QEMU_TEST_EXPECT='saeos C process: PASS' \
		./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 1G -smp 2

nasm-port make-port: %-port: c-sdk
	SAEOS_CLANG=$(SAEOS_CLANG) SAEOS_AR=$(SAEOS_AR) bash $(C_SDK_SRC)/build-port.sh $* $(C_SDK) $(C_PORTS)
	./scripts/check-user-elf.sh $(C_PORTS)/bin/$*

.PHONY: bash-port bash-build-tools native-bash-test coreutils-source coreutils-port gnu-utils-source gnu-utils-port doas-port initramfs-gnu initramfs-dev-gnu native-coreutils-test gnu-coreutils-test
bash-port: dynamic-sdk
	SAEOS_CLANG=$(SAEOS_CLANG) SAEOS_AR=$(SAEOS_AR) bash $(C_SDK_SRC)/bash/build.sh $(C_SDK) $(C_PORTS)
	@readelf -l $(C_PORTS)/bin/bash | grep -q '/lib/ld-saeos-x86_64.so.1'
	@readelf -d $(C_PORTS)/bin/bash | grep -q 'libc.so.1'
	@test "$$(readelf -d $(C_PORTS)/bin/bash | grep -c '(NEEDED)')" = 1

bash-build-tools: c-sdk
	SAEOS_CLANG=$(SAEOS_CLANG) SAEOS_AR=$(SAEOS_AR) bash $(C_SDK_SRC)/bash/build-tools.sh $(C_SDK) $(C_PORTS)
	@for tool in awk chmod cmp cp expr grep od rmdir sed sort test tr; do ./scripts/check-user-elf.sh $(C_PORTS)/bash-tools/$$tool || exit; done

coreutils-source:
	bash $(C_SDK_SRC)/coreutils/prepare.sh $(C_PORTS)

coreutils-port: dynamic-sdk coreutils-source
	SAEOS_CLANG=$(SAEOS_CLANG) SAEOS_AR=$(SAEOS_AR) bash $(C_SDK_SRC)/coreutils/build.sh $(C_SDK) $(C_PORTS)

gnu-utils-source:
	bash $(C_SDK_SRC)/gnu-utils/prepare.sh $(C_PORTS)

gnu-utils-port: dynamic-sdk gnu-utils-source
	SAEOS_CLANG=$(SAEOS_CLANG) SAEOS_AR=$(SAEOS_AR) bash $(C_SDK_SRC)/gnu-utils/build.sh $(C_SDK) $(C_PORTS)

doas-port: dynamic-sdk
	SAEOS_CLANG=$(SAEOS_CLANG) SAEOS_AR=$(SAEOS_AR) bash $(C_SDK_SRC)/opendoas/build.sh $(C_SDK) $(C_PORTS)
	@readelf -l $(C_PORTS)/opendoas/bin/doas | grep -q '/lib/ld-saeos-x86_64.so.1'
	@readelf -d $(C_PORTS)/opendoas/bin/doas | grep -q 'libc.so.1'
	@test "$$(readelf -d $(C_PORTS)/opendoas/bin/doas | grep -c '(NEEDED)')" = 1

.PHONY: wayland-abi-test wayland-fetch wayland-ports initramfs-wayland dev-wayland wayland-test
wayland-abi-test: dynamic-sdk
	mkdir -p $(C_SDK)/tests
	SAEOS_CLANG=$(SAEOS_CLANG) $(C_SDK)/saeos-cc -pie -O2 $(C_SDK_SRC)/wayland/wayland-abi-test.c -o $(C_SDK)/tests/wayland-abi-test
	$(MKINITRAMFS) build $(C_SDK_SRC)/wayland/wayland-abi.toml -o $(C_SDK)/tests/wayland-abi.cpio
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,user-test
	INITRAMFS=$(C_SDK)/tests/wayland-abi.cpio CMDLINE='init=/test/wayland-abi-test' QEMU_TEST_EXPECT='wayland abi test PASS' ./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 1G -smp 2
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),rtc,user-test
	INITRAMFS=$(C_SDK)/tests/wayland-abi.cpio CMDLINE='init=/test/wayland-abi-test' QEMU_TEST_EXPECT='wayland abi test PASS' ./scripts/run-qemu-test.sh $(UEFI_TEST_IMAGE) -m 1G -smp 2

wayland-fetch:
	bash $(C_SDK_SRC)/wayland/fetch.sh $(C_PORTS)

wayland-ports: dynamic-sdk wayland-fetch
	SAEOS_CLANG=$(SAEOS_CLANG) SAEOS_AR=$(SAEOS_AR) bash $(C_SDK_SRC)/wayland/build-libs.sh $(C_SDK) $(C_PORTS)
	SAEOS_CLANG=$(SAEOS_CLANG) SAEOS_AR=$(SAEOS_AR) bash $(C_SDK_SRC)/wayland/build-wlroots.sh $(C_SDK) $(C_PORTS)

ifeq ($(GNU_CORE_UTILS_ENABLED),)
initramfs-wayland: userspace wayland-ports
	$(MKINITRAMFS) build initramfs.toml --add-manifest $(C_SDK_SRC)/wayland/wayland-runtime-base.toml --add-manifest $(C_SDK_SRC)/wayland/wayland-initramfs.toml -o $(C_PORTS)/initramfs-wayland.cpio
else
initramfs-wayland: initramfs-gnu wayland-ports
	$(MKINITRAMFS) build target/initramfs-gnu.toml --add-manifest $(C_SDK_SRC)/wayland/wayland-initramfs.toml -o $(C_PORTS)/initramfs-wayland.cpio
endif

dev-wayland: olddefconfig initramfs-wayland
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),rtc,virtio-gpu,gpm
	INITRAMFS=$(C_PORTS)/initramfs-wayland.cpio CMDLINE='saeos.tty=shared XDG_RUNTIME_DIR=/run/user/0' \
		./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi -m 2G -smp 2 -vga std -display gtk $(MULTI_GPU_A_DEVICE) $(QEMU_ARGS)

wayland-test: initramfs-wayland
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,user-test,virtio-gpu,gpm
	INITRAMFS=$(C_PORTS)/initramfs-wayland.cpio CMDLINE='init=/bin/sh -- /usr/bin/run-wayland-test.sh' \
		QEMU_TEST_EXPECT='saeos-wl-demo: committed' \
		QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' 'saeos-wl-demo: committed|$(abspath target/wayland-bios.ppm)|saeos-gpu-a')" \
		./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 2G -smp 2 -vga std -nic none $(MULTI_GPU_A_DEVICE)
	python3 $(C_SDK_SRC)/wayland/check-screendump.py $(abspath target/wayland-bios.ppm) ff3366 153600

gnu-coreutils-test: initramfs-gnu
	$(MKINITRAMFS) build target/initramfs-gnu.toml --add-manifest $(C_SDK_SRC)/coreutils/gnu-switch-test.toml -o $(C_PORTS)/gnu-coreutils-test.cpio
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,virtio-rng,user-test
	INITRAMFS=$(C_PORTS)/gnu-coreutils-test.cpio CMDLINE='loglevel=warn init=/bin/sh -- /test/gnu-switch-test.sh' \
		QEMU_TEST_EXPECT="$$(printf 'GNU coreutils.*9\.7\nlibc\.so\.1 => /lib/libc\.so\.1\n/dev/tty\ntty-silent-status-0\nnot a tty\nnotty-status-1\nstty-a-status-0\n25 80\nstty-noecho-status-0\nstty-sane-status-0\nstdbuf-auto-ok\n2 /tmp/gnu-work/uniq\.txt\nsha256-status-0\nsysctl-status-0\nmount-status-0\nlspci-status-0\n4755\ndoas-conf-status-0\npatch-cmp-status-0\ngzip-roundtrip-ok\ngawk-sum-60\n/bin/ls\ntime-status-0\nbc-out-42\ndc-out-7\ned-out-hello-saeos\nm4-out-SAEOS-OK\nfind-xargs-count-2\ntar-gz-roundtrip-ok\ncpio-roundtrip-ok\nGNU_CORE_UTILS=y image test: PASS')" \
		./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 1G $(DEV_RNG)

native-bash-test: initramfs-dev
	$(MKINITRAMFS) build target/dev-image.toml --add-manifest $(C_SDK_SRC)/bash/test-initramfs.toml -o $(C_PORTS)/native-bash-test.cpio
	cargo build --release -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	INITRAMFS=$(C_PORTS)/native-bash-test.cpio CMDLINE='loglevel=warn init=/bin/bash -- --noprofile --norc /test/bash-native-test.sh' \
		QEMU_TEST_TIMEOUT=$${QEMU_TEST_TIMEOUT:-3600} QEMU_TEST_EXPECT="$$(printf 'SaeOS cross-built Bash: PASS\nSaeOS guest-built Bash: PASS')" \
		./scripts/run-qemu-test.sh ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/release/$(KERNEL) -m $(DEV_RUN_MEM) -smp 2 $(ACCEL_ARGS)

native-coreutils-test: initramfs-dev
	$(MKINITRAMFS) build target/dev-image.toml --add-manifest $(C_SDK_SRC)/coreutils/test-initramfs.toml -o $(C_PORTS)/native-coreutils-test.cpio
	cargo build --release -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,virtio-rng,user-test
	INITRAMFS=$(C_PORTS)/native-coreutils-test.cpio CMDLINE='loglevel=warn init=/bin/bash -- --noprofile --norc /test/coreutils-native-test.sh' \
		QEMU_TEST_TIMEOUT=$${QEMU_TEST_TIMEOUT:-3600} QEMU_TEST_EXPECT="$$(printf 'GNU Coreutils dynamic smoke suite: PASS\nSaeOS guest-built dynamic Coreutils: PASS')" \
		./scripts/run-qemu-test.sh ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/release/$(KERNEL) -m $(DEV_RUN_MEM) -smp 1 $(ACCEL_ARGS) $(DEV_RNG)

c-port-fixture: c-sdk
	mkdir -p $(C_SDK)/tests
	SAEOS_CLANG=$(SAEOS_CLANG) $(C_SDK)/saeos-cc -std=c11 -O2 -Wall -Wextra -Werror $(C_SDK_SRC)/port-test.c -o $(C_SDK)/tests/port-test
	./scripts/check-user-elf.sh $(C_SDK)/tests/port-test
	bash $(C_SDK_SRC)/prepare-port-test.sh $(C_PORTS)/fixture
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,user-test

nasm-port-test: nasm-port c-port-fixture
	$(MKINITRAMFS) build $(C_SDK_SRC)/port-initramfs.toml -o $(C_PORTS)/nasm-test.cpio
	INITRAMFS=$(C_PORTS)/nasm-test.cpio CMDLINE='init=/test/port-test -- nasm' QEMU_TEST_EXPECT='saeos NASM: PASS' \
		./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 1G -smp 2

make-port-test: nasm-port make-port c-port-fixture
	$(USER_BUILD) -p sh
	$(MKINITRAMFS) build $(C_SDK_SRC)/port-initramfs.toml -o $(C_PORTS)/make-test.cpio --test-fixtures
	INITRAMFS=$(C_PORTS)/make-test.cpio CMDLINE='init=/test/port-test -- make' QEMU_TEST_EXPECT='saeos parallel Make: PASS' \
		./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 1G -smp 2

# OpenSSL is opt-in: normal userspace/image targets never download its sources.
.PHONY: openssl-port openssl-ca openssl-userspace initramfs-openssl run-openssl run-openssl-uefi openssl-test
openssl-port: c-sdk
	SAEOS_AR=$(SAEOS_AR) bash userspace/c-sdk/openssl/build.sh $(C_SDK) $(C_PORTS)
	./scripts/check-user-elf.sh $(C_PORTS)/bin/openssl

openssl-ca:
	bash userspace/c-sdk/openssl/ca.sh $(C_PORTS)

openssl-userspace: openssl-port
	CARGO_TARGET_DIR=target/openssl-userspace $(USER_BUILD) -p coreutils --features openssl-https
	./scripts/check-user-elf.sh target/openssl-userspace/x86_64-saeos/release/curl

initramfs-openssl: userspace openssl-userspace openssl-ca
	python3 scripts/openssl-image.py
	$(MKINITRAMFS) build target/openssl-image.toml -o target/initramfs-openssl.cpio

OPENSSL_NET ?= -nic user,model=e1000

run-openssl: olddefconfig initramfs-openssl $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS) --features e1000,rtc,virtio-blk
	INITRAMFS=target/initramfs-openssl.cpio CMDLINE='$(CMDLINE)' ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) -m $(RUN_MEM) $(ACCEL_ARGS) $(OPENSSL_NET) $(DISK_ARGS) $(QEMU_ARGS)

run-openssl-uefi: olddefconfig initramfs-openssl $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS) --features e1000,rtc,virtio-blk
	INITRAMFS=target/initramfs-openssl.cpio CMDLINE='$(CMDLINE)' ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi -m $(RUN_MEM) $(ACCEL_ARGS) $(OPENSSL_NET) $(DISK_ARGS) $(QEMU_ARGS)

LUA_DISTFILE := $(C_PORTS)/distfiles/lua-5.4.9.tar.gz

$(LUA_DISTFILE):
	mkdir -p $(dir $@)
	@set -eu; tmp=$$(mktemp "$@.XXXXXX"); trap 'rm -f "$$tmp"' EXIT; \
		curl --fail --show-error --silent --location https://www.lua.org/ftp/$(notdir $@) -o "$$tmp"; \
		sha=$$(cut -d' ' -f1 $(C_SDK_SRC)/llvm/lua.sha256); \
		printf '%s  %s\n' "$$sha" "$$tmp" | sha256sum -c -; mv "$$tmp" "$@"

.PHONY: native-lua-test native-dynamic-lua-test ldso-bench ldso-perf-test
.PHONY: ldso-audit-bench ldso-perf-v12-test
ldso-audit-bench: initramfs-dev $(LUA_DISTFILE)
	+python3 scripts/ldso-perf.py $(MAKE) --audit

ldso-perf-v12-test: initramfs-dev $(LUA_DISTFILE) target/v12/.built target/v13/.built
	+python3 scripts/ldso-perf.py $(MAKE) --legacy

ldso-perf-test: initramfs-dev $(LUA_DISTFILE) target/v14/.built
	+python3 scripts/ldso-perf.py $(MAKE)

.PHONY: ldso-namespace-bench
ldso-namespace-bench: initramfs-dev $(LUA_DISTFILE)
	+python3 scripts/ldso-perf.py $(MAKE) --namespaces

ldso-bench: LUA_TEST_FLAGS = -DDYNAMIC_LUA -DLDSO_BENCH
ldso-bench: export LDSO_BENCH = 1
ldso-bench: export DYNAMIC_LUA_TEST = 1
native-dynamic-lua-test: LUA_TEST_FLAGS = -DDYNAMIC_LUA
native-dynamic-lua-test: export DYNAMIC_LUA_TEST = 1
native-lua-test native-dynamic-lua-test ldso-bench: initramfs-dev $(LUA_DISTFILE)
	$(C_SDK)/saeos-cc -O2 -Wall -Wextra -Werror $(LUA_TEST_FLAGS) $(C_SDK_SRC)/llvm/native-test.c -o target/native-toolchain/native-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),e1000,rtc,user-test
	python3 scripts/native-lua-test.py ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) $(LUA_DISTFILE) $(if $(filter true,$(KVM)),--kvm)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),e1000,rtc,user-test
	python3 scripts/native-lua-test.py ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(LUA_DISTFILE) $(if $(filter true,$(KVM)),--kvm)
