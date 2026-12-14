PIC_BUILD = --release -Zjson-target-spec -Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem --target userspace/x86_64-saeos-pic.json
PIC_OUT := target/x86_64-saeos-pic/release
DYN_LIB := $(C_SDK)/lib
DYN_CC = SAEOS_CLANG=$(SAEOS_CLANG) $(C_SDK)/saeos-cc

.PHONY: dynamic-sdk
dynamic-sdk: c-sdk
	cargo build $(PIC_BUILD) -p ldso
	cargo rustc $(PIC_BUILD) -p libsaeos --features shared-libc --lib --crate-type staticlib
	$(MKHEADERS) --exports > $(DYN_LIB)/exports
	python3 scripts/libc-abi.py $(DYN_LIB)
	llvm-objcopy --set-symbols-visibility=$(DYN_LIB)/exports=default $(PIC_OUT)/liblibsaeos.a $(DYN_LIB)/pic.a
	$(DYN_CC) -fPIC -c $(C_SDK_SRC)/crt-dso.S -o $(DYN_LIB)/crt-dso.o
	$(DYN_CC) -fPIC -c $(C_SDK_SRC)/Scrt1.S -o $(DYN_LIB)/Scrt1.o
	$(DYN_CC) -fPIC -O2 -c $(C_SDK_SRC)/strtold.c -o $(DYN_LIB)/pic-strtold.o
	ld.lld -shared -Bsymbolic -z now -z relro -z defs --gc-sections --version-script=$(DYN_LIB)/libc.map -soname libc.so.1 -o $(DYN_LIB)/libc.so.1 --whole-archive $(DYN_LIB)/pic.a --no-whole-archive $(DYN_LIB)/pic-strtold.o
	ld.lld -shared -Bsymbolic -z now -z relro -z defs --gc-sections --version-script=$(DYN_LIB)/compat.map -soname libc.so.1 -o $(C_SDK)/compat/v1.2/libc.so.1 --whole-archive $(DYN_LIB)/pic.a --no-whole-archive $(DYN_LIB)/pic-strtold.o
	echo 'INPUT ( /lib/libc.so.1 )' > $(DYN_LIB)/guest-lib.so
	for lib in c dl m pthread rt; do echo 'INPUT ( libc.so.1 )' > $(DYN_LIB)/lib$$lib.so; done
	install -m755 $(PIC_OUT)/ldso $(DYN_LIB)/ld-saeos-x86_64.so.1
	python3 scripts/check-dynamic.py $(DYN_LIB)

.PHONY: ldso-test ldso-lazy-test ldso-debug-test ldso-binding-test ldso-kernel-test dlopen-test ldso-tls-test ldso-preload-test rtld-next-test ldso-stress-test ldso-host-test dynamic-test dynamic-image
DIRECT_FLAGS = -pie -O2 $(C_SDK_SRC)/direct.c -L$(C_SDK)/tests -ldirect -Wl,--dynamic-linker=/missing/ld.so
.PHONY: ldso-version-test dlvsym-test libc-abi-test
ldso-version-test dlvsym-test libc-abi-test: ldso-test

target/v12/.built: scripts/ldso-history.sh
	bash $<
	touch $@

VER_TEST = $(C_SDK)/tests
VER_PROVIDER = -shared -fPIC $(C_SDK_SRC)/versions.c -Wl,--version-script=$(C_SDK_SRC)/versions.map,-soname,libversions.so
VER_CLIENT = $(C_SDK_SRC)/version-client.c -L$(VER_TEST) -lversions -Wl,-z,lazy,-rpath,/test
target/v13/.built: scripts/ldso-history.sh
	bash $< v13
	touch $@

target/v14/.built: scripts/ldso-history.sh
	bash $< v14
	touch $@

AUDIT_TESTS = dlmopen-test ldso-namespace-test ldso-namespace-tls-test ldso-namespace-thread-test ldso-namespace-audit-test ldso-introspection-test ldso-link-map-test ldso-debugger-test ldso-audit-test ldso-audit-binding-test ldso-audit-isolation-test
.PHONY: $(AUDIT_TESTS) ldso-gdb-test
$(AUDIT_TESTS): ldso-test

.PHONY: ldso-namespace-gdb-test
ldso-namespace-gdb-test: dynamic-image
	python3 scripts/ldso-gdb.py target/$(BIOS_TARGET)/debug/$(KERNEL) $(VER_TEST) --namespaces

ldso-gdb-test: dynamic-image
	python3 scripts/ldso-gdb.py target/$(BIOS_TARGET)/debug/$(KERNEL) $(VER_TEST)

dynamic-image: dynamic-sdk target/v12/.built target/v13/.built target/v14/.built
	mkdir -p $(VER_TEST)
	$(DYN_CC) $(VER_PROVIDER) -Wl,--hash-style=gnu -o $(VER_TEST)/libversions.so
	$(DYN_CC) $(VER_PROVIDER) -Wl,--hash-style=sysv -o $(VER_TEST)/sysv.so
	$(DYN_CC) -pie -Wl,--no-pie -g $(C_SDK_SRC)/inspect-test.c -o $(VER_TEST)/inspect
	$(DYN_CC) -shared -fPIC $(C_SDK_SRC)/audit-helper.c -o $(VER_TEST)/libhelper.so
	for mode in LOG REDIRECT BAD INVALID SECOND; do $(DYN_CC) -shared -fPIC -D$$mode $(C_SDK_SRC)/auditor.c -L$(VER_TEST) -lhelper -Wl,-rpath,/test -o $(VER_TEST)/$$mode.so || exit; done
	$(DYN_CC) -pie -Wl,-z,lazy,-rpath,/test $(C_SDK_SRC)/audit-client.c -L$(VER_TEST) -lversions -o $(VER_TEST)/audit-client
	$(DYN_CC) -shared -fPIC $(VER_CLIENT) -o $(VER_TEST)/ver-client.so
	$(DYN_CC) -pie -fno-pic -DEXEC $(VER_CLIENT) -Wl,--no-pie -o $(VER_TEST)/copy
	$(DYN_CC) -shared -fPIC -O2 -DUNRELATED $(C_SDK_SRC)/plugin.c -o $(C_SDK)/tests/plugin.so
	python3 scripts/version-fixtures.py $(VER_TEST)
	$(DYN_CC) -shared -fPIC -O2 -DUNRESOLVED $(C_SDK_SRC)/plugin.c -o $(C_SDK)/tests/broken.so
	$(DYN_CC) -shared -fPIC -O2 $(C_SDK_SRC)/plugin.c -o $(C_SDK)/tests/libdirect.so
	$(DYN_CC) -shared -fPIC -O2 -DLAYER=1 $(C_SDK_SRC)/preload-layer.c -o $(C_SDK)/tests/one.so
	$(DYN_CC) -shared -fPIC -O2 -DLAYER=2 $(C_SDK_SRC)/preload-layer.c -o $(C_SDK)/tests/two.so
	$(DYN_CC) -shared -fPIC -O2 -DLOCAL $(C_SDK_SRC)/preload-layer.c -L$(C_SDK)/tests -Wl,--no-as-needed,-rpath,/extra -ldirect -o $(C_SDK)/tests/local.so
	$(DYN_CC) -pie -O2 -Wl,-E,-rpath,/extra $(C_SDK_SRC)/preload-test.c -L$(C_SDK)/tests -ldirect -o $(C_SDK)/tests/preload
	$(DYN_CC) $(DIRECT_FLAGS) -o $(C_SDK)/tests/direct
	$(DYN_CC) $(DIRECT_FLAGS) -Wl,--no-pie -o $(C_SDK)/tests/fixed
	$(DYN_CC) -shared -fPIC -Wl,-z,lazy -O2 $(C_SDK_SRC)/plugin.c -o $(C_SDK)/tests/lazy-plugin.so
	$(DYN_CC) -shared -fPIC -Wl,-z,lazy -O2 $(C_SDK_SRC)/lazy-abi.c -o $(C_SDK)/tests/libabi.so
	$(DYN_CC) -shared -fPIC -Wl,-z,lazy -O2 $(C_SDK_SRC)/lazy-client.c -o $(C_SDK)/tests/client.so
	$(DYN_CC) -shared -fPIC -Wl,-z,lazy -O2 -DBROKEN $(C_SDK_SRC)/lazy-client.c -o $(C_SDK)/tests/missing.so
	$(DYN_CC) -pie -Wl,-z,lazy,-rpath,/test -O2 $(C_SDK_SRC)/lazy-test.c -L$(C_SDK)/tests -labi -o $(C_SDK)/tests/lazy
	$(DYN_CC) -pie -O2 $(C_SDK_SRC)/dynamic-test.c -o $(C_SDK)/tests/dynamic
	$(DYN_CC) -shared -fPIC -Wl,-z,lazy -O2 $(C_SDK_SRC)/namespace-plugin.c -o $(VER_TEST)/ns.so
	$(DYN_CC) -shared -fPIC -DOVERSIZE -O2 $(C_SDK_SRC)/namespace-plugin.c -o $(VER_TEST)/big.so
	$(DYN_CC) -shared -fPIC -DAUDITOR -O2 $(C_SDK_SRC)/namespace-plugin.c -o $(VER_TEST)/ns-audit.so
	$(DYN_CC) -pie -Wl,--no-pie -g $(C_SDK_SRC)/namespace-test.c -o $(VER_TEST)/namespaces
	$(DYN_CC) -pie -O2 $(C_SDK_SRC)/vdso-test.c -o $(VER_TEST)/vdso-test
	python3 scripts/check-plt.py $(C_SDK)/tests
	$(MKINITRAMFS) build $(C_SDK_SRC)/dynamic.toml -o $(C_SDK)/tests/dynamic.cpio
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,user-test

.PHONY: vdso-test
vdso-test: dynamic-image
	INITRAMFS=$(C_SDK)/tests/dynamic.cpio CMDLINE='init=/test/vdso-test' QEMU_TEST_EXPECT='vdso test PASS' ./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 1G -smp 2
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),rtc,user-test
	INITRAMFS=$(C_SDK)/tests/dynamic.cpio CMDLINE='init=/test/vdso-test' QEMU_TEST_EXPECT='vdso test PASS' ./scripts/run-qemu-test.sh $(UEFI_TEST_IMAGE) -m 1G -smp 2

ldso-test: dynamic-image
	INITRAMFS=$(C_SDK)/tests/dynamic.cpio CMDLINE='init=/test/dynamic' QEMU_TEST_EXPECT="$$(printf 'namespace isolation PASS\nloader introspection PASS\naudit lifecycle PASS\naudit client PASS\nversions: checking TEST_2\nnumber@TEST_1 mode=lazy\nversioning and mixed ABI PASS\nlazy binding and statistics PASS\ndynamic fini PASS\npreload chain PASS\npreload fini PASS\none.so => /test/one.so\nwarning: cannot open preload')" ./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 1G -smp 2
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),rtc,user-test
	INITRAMFS=$(C_SDK)/tests/dynamic.cpio CMDLINE='init=/test/dynamic' QEMU_TEST_EXPECT="$$(printf 'namespace isolation PASS\nloader introspection PASS\naudit lifecycle PASS\naudit client PASS\nversions: checking TEST_2\nnumber@TEST_1 mode=lazy\nversioning and mixed ABI PASS\nlazy binding and statistics PASS\ndynamic fini PASS\npreload chain PASS\npreload fini PASS\none.so => /test/one.so\nwarning: cannot open preload')" ./scripts/run-qemu-test.sh $(UEFI_TEST_IMAGE) -m 1G -smp 2

ldso-kernel-test dlopen-test ldso-tls-test ldso-preload-test rtld-next-test ldso-lazy-test ldso-debug-test ldso-binding-test: ldso-test

.PHONY: ldso-namespace-stress-test
ldso-namespace-stress-test: ldso-stress-test
ldso-stress-test: dynamic-image
	cargo build --release -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,user-test
	INITRAMFS=$(C_SDK)/tests/dynamic.cpio CMDLINE='init=/test/dynamic -- stress' QEMU_TEST_EXPECT='dynamic stress PASS' QEMU_TEST_TIMEOUT=3600 ./scripts/run-qemu-test.sh ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/release/$(KERNEL) $(ACCEL_ARGS) -m 1G -smp 2

ldso-host-test:
	cargo test -p saeos-elf -p ldso --lib
	cargo test -p host-tests exec_tests

.NOTPARALLEL: dynamic-test
dynamic-test: ldso-host-test c-runtime-test c-sdk-test ldso-test ldso-stress-test native-dynamic-lua-test
