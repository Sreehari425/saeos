PIC_BUILD = --release -Zjson-target-spec -Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem --target userspace/x86_64-saeos-pic.json
PIC_OUT := target/x86_64-saeos-pic/release
DYN_LIB := $(C_SDK)/lib
DYN_CC = SAEOS_CLANG=$(SAEOS_CLANG) $(C_SDK)/saeos-cc

.PHONY: dynamic-sdk
dynamic-sdk: c-sdk
	cargo build $(PIC_BUILD) -p ldso
	cargo rustc $(PIC_BUILD) -p libsaeos --features shared-libc --lib --crate-type staticlib
	$(MKHEADERS) --exports > $(DYN_LIB)/libc.map
	sed -n 's/^\([a-zA-Z_][a-zA-Z_0-9]*\);$$/\1/p' $(DYN_LIB)/libc.map > $(DYN_LIB)/exports
	llvm-objcopy --set-symbols-visibility=$(DYN_LIB)/exports=default $(PIC_OUT)/liblibsaeos.a $(DYN_LIB)/pic.a
	$(DYN_CC) -fPIC -c $(C_SDK_SRC)/crt-dso.S -o $(DYN_LIB)/crt-dso.o
	$(DYN_CC) -fPIC -c $(C_SDK_SRC)/Scrt1.S -o $(DYN_LIB)/Scrt1.o
	$(DYN_CC) -fPIC -O2 -c $(C_SDK_SRC)/strtold.c -o $(DYN_LIB)/pic-strtold.o
	ld.lld -shared -Bsymbolic -z now -z relro -z defs --gc-sections --version-script=$(DYN_LIB)/libc.map -soname libc.so.1 -o $(DYN_LIB)/libc.so.1 --whole-archive $(DYN_LIB)/pic.a --no-whole-archive $(DYN_LIB)/pic-strtold.o
	echo 'INPUT ( /lib/libc.so.1 )' > $(DYN_LIB)/guest-lib.so
	for lib in c dl m pthread; do echo 'INPUT ( libc.so.1 )' > $(DYN_LIB)/lib$$lib.so; done
	install -m755 $(PIC_OUT)/ldso $(DYN_LIB)/ld-saeos-x86_64.so.1
	python3 scripts/check-dynamic.py $(DYN_LIB)

.PHONY: ldso-test ldso-lazy-test ldso-debug-test ldso-binding-test ldso-kernel-test dlopen-test ldso-tls-test ldso-preload-test rtld-next-test ldso-stress-test ldso-host-test dynamic-test dynamic-image
DIRECT_FLAGS = -pie -O2 $(C_SDK_SRC)/direct.c -L$(C_SDK)/tests -ldirect -Wl,--dynamic-linker=/missing/ld.so
dynamic-image: dynamic-sdk
	mkdir -p $(C_SDK)/tests
	$(DYN_CC) -shared -fPIC -O2 -DUNRELATED $(C_SDK_SRC)/plugin.c -o $(C_SDK)/tests/plugin.so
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
	python3 scripts/check-plt.py $(C_SDK)/tests
	$(MKINITRAMFS) build $(C_SDK_SRC)/dynamic.toml -o $(C_SDK)/tests/dynamic.cpio
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,user-test

ldso-test: dynamic-image
	INITRAMFS=$(C_SDK)/tests/dynamic.cpio CMDLINE='init=/test/dynamic' QEMU_TEST_EXPECT="$$(printf 'lazy binding and statistics PASS\ndynamic fini PASS\npreload chain PASS\npreload fini PASS\none.so => /test/one.so\nwarning: cannot open preload')" ./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 1G -smp 2
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),rtc,user-test
	INITRAMFS=$(C_SDK)/tests/dynamic.cpio CMDLINE='init=/test/dynamic' QEMU_TEST_EXPECT="$$(printf 'lazy binding and statistics PASS\ndynamic fini PASS\npreload chain PASS\npreload fini PASS\none.so => /test/one.so\nwarning: cannot open preload')" ./scripts/run-qemu-test.sh $(UEFI_TEST_IMAGE) -m 1G -smp 2

ldso-kernel-test dlopen-test ldso-tls-test ldso-preload-test rtld-next-test ldso-lazy-test ldso-debug-test ldso-binding-test: ldso-test

ldso-stress-test: dynamic-image
	cargo build --release -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),rtc,user-test
	INITRAMFS=$(C_SDK)/tests/dynamic.cpio CMDLINE='init=/test/dynamic -- stress' QEMU_TEST_EXPECT='dynamic stress PASS' QEMU_TEST_TIMEOUT=3600 ./scripts/run-qemu-test.sh ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/release/$(KERNEL) $(ACCEL_ARGS) -m 1G -smp 2

ldso-host-test:
	cargo test -p saeos-elf -p ldso --lib
	cargo test -p host-tests exec_tests

.NOTPARALLEL: dynamic-test
dynamic-test: ldso-host-test c-runtime-test c-sdk-test ldso-test ldso-stress-test native-dynamic-lua-test
