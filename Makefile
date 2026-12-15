RATCONF := cargo run --quiet -p ratconf --
KERNEL := saeos
BIOS_TARGET := x86_64-unknown-none
UEFI_TARGET := x86_64-unknown-uefi
QEMU_ARGS ?=
# A sound card to hear: `make run SOUND=pipewire` (or pa, alsa, sdl, ...)
# adds a card played through that QEMU audio backend: AC'97, or HD Audio
# with SOUND_CARD=hda.
SOUND ?=
SOUND_CARD ?= ac97
# KVM: guests run on the host CPU instead of being emulated (TCG), many
# times faster. On wherever the host has /dev/kvm; `KVM=false` emulates.
KVM_AVAILABLE := $(if $(wildcard /dev/kvm),true,false)
KVM ?= $(KVM_AVAILABLE)
ifeq ($(KVM),true)
ifneq ($(KVM_AVAILABLE),true)
$(error KVM=true, but this host has no /dev/kvm (use KVM=false))
endif
ACCEL_ARGS := -accel kvm
else ifeq ($(KVM),false)
ACCEL_ARGS :=
else
$(error KVM must be true or false, not '$(KVM)')
endif
# Memory for `make run*`: QEMU's default 128 MiB is too little for a big
# initramfs (UEFI needs it in one piece, and the kernel unpacks a copy).
# QEMU_ARGS come after it, so `QEMU_ARGS="-m 4G"` still wins.
RUN_MEM ?= 1G
COMMA := ,
AC97_DEVICES = -device AC97$(COMMA)audiodev=snd
HDA_DEVICES = -device intel-hda -device hda-output$(COMMA)audiodev=snd
SOUND_DEVICES = $(if $(filter hda,$(SOUND_CARD)),$(HDA_DEVICES),$(AC97_DEVICES))
SOUND_ARGS = $(if $(SOUND),-audiodev $(SOUND)$(COMMA)id=snd $(SOUND_DEVICES))
# Persistent VirtIO disk image auto-created on first `make run*` and mounted at
# /mnt/virtio via /etc/fstab. Override path/size (`DISK=foo.img DISK_SIZE=8G`)
# or disable (`DISK=` or `DISK=none`). Run `make mkdisk` to recreate it fresh.
DISK ?= target/disk.img
DISK_SIZE ?= 4G
DISK_ENABLED = $(if $(filter-out none false,$(DISK)),$(DISK),)
DISK_ARGS = $(if $(DISK_ENABLED),-drive file=$(DISK_ENABLED)$(COMMA)format=raw$(COMMA)if=none$(COMMA)id=d0 -device virtio-blk-pci$(COMMA)drive=d0$(COMMA)disable-legacy=on)
DISK_DEP = $(if $(DISK_ENABLED),ensure-disk,)
FEATURES = $(shell if [ -f .config ]; then cargo run --quiet -p ratconf -- features 2>/dev/null; fi)
FEATURE_ARGS = $(if $(FEATURES),--features $(FEATURES),)

# The initramfs (built from initramfs.toml) and kernel command line given to
# the run and debug targets: make run-debug CMDLINE="loglevel=debug".
# Set GNU_CORE_UTILS=y to replace overlapping SaeOS Rust coreutils with
# dynamically linked GNU Coreutils 9.7 (including tty, stty, and stdbuf).
GNU_CORE_UTILS ?= n
GNU_CORE_UTILS_ENABLED := $(filter y yes true 1,$(GNU_CORE_UTILS))
IS_DEV ?= n
IS_DEV_ENABLED := $(filter y yes true 1,$(IS_DEV))
MKINITRAMFS := cargo run --quiet -p mkinitramfs --
INITRAMFS_BASE_IMAGE := target/initramfs.cpio
INITRAMFS_GNU_IMAGE := target/initramfs-gnu.cpio
INITRAMFS_IMAGE := $(if $(GNU_CORE_UTILS_ENABLED),$(INITRAMFS_GNU_IMAGE),$(INITRAMFS_BASE_IMAGE))
INITRAMFS_TARGET := $(if $(GNU_CORE_UTILS_ENABLED),initramfs-gnu,initramfs)
DEV_INITRAMFS_BASE_IMAGE := target/initramfs-dev.cpio
DEV_INITRAMFS_GNU_IMAGE := target/initramfs-dev-gnu.cpio
DEV_INITRAMFS_IMAGE := $(if $(GNU_CORE_UTILS_ENABLED),$(DEV_INITRAMFS_GNU_IMAGE),$(DEV_INITRAMFS_BASE_IMAGE))
DEV_INITRAMFS_TARGET := $(if $(GNU_CORE_UTILS_ENABLED),initramfs-dev-gnu,initramfs-dev)
DEV_KERNEL_PROFILE ?= dev-kernel
DEV_KERNEL_DIR = $(if $(filter dev,$(DEV_KERNEL_PROFILE)),debug,$(DEV_KERNEL_PROFILE))
INITRAMFS_TEST_IMAGE := target/initramfs-test.cpio
CMDLINE ?=
BOOT_ENV = INITRAMFS=$(INITRAMFS_IMAGE) CMDLINE='$(CMDLINE)'
SSH_DEV_DIR := target/ssh-dev
SSHD ?= false
DEBUG_SSH = $(or $(filter true,$(SSHD)),$(filter saeos.sshd=on,$(CMDLINE)))
DEBUG_CMDLINE = $(if $(DEBUG_SSH),$(if $(filter saeos.sshd=on,$(CMDLINE)),$(CMDLINE),saeos.sshd=on $(CMDLINE)),$(CMDLINE))
DEBUG_INITRAMFS = $(if $(DEBUG_SSH),ssh-dev-image,$(INITRAMFS_TARGET))
DEBUG_BOOT_ENV = INITRAMFS='$(if $(DEBUG_SSH),$(SSH_DEV_DIR)/initramfs.cpio,$(INITRAMFS_IMAGE))' CMDLINE='$(DEBUG_CMDLINE)'
DEBUG_RUNNER = $(if $(DEBUG_SSH),bash ./scripts/run-qemu-ssh.sh)
DEBUG_CPU = $(if $(DEBUG_SSH),$(if $(filter -cpu,$(QEMU_ARGS)),,-cpu $(if $(filter true,$(KVM)),host,max)))

# Fixed feature sets for the automated QEMU tests, independent of .config.
TEST_FEATURES := serial,apic,apic-timer,pit,tsc,keyboard,ac97,hda,bochs-vbe,procfs,kernel-shell,iommu,smp,virtio-rng,virtio-blk
# The fewest features a kernel builds with (configs/tinyconfig.toml).
TINY_FEATURES := serial,vga-text
BIOS_TEST_FEATURES := $(TEST_FEATURES),vga-text
UEFI_TEST_FEATURES := $(TEST_FEATURES),framebuffer
# Keep PS/2 out of these builds so monitor keystrokes must travel through USB.
USB_KEYBOARD_FEATURES := $(subst $(COMMA)keyboard,,$(TEST_FEATURES)),usb-keyboard
USB_KEYBOARD_TARGET := target/usb-keyboard
USB_KEYBOARD_BIOS := $(USB_KEYBOARD_TARGET)/$(BIOS_TARGET)/debug/$(KERNEL)
USB_KEYBOARD_UEFI := $(USB_KEYBOARD_TARGET)/$(UEFI_TARGET)/debug/$(KERNEL).efi
USB_KEYBOARD_BUILD := cargo build -p $(KERNEL) --target-dir $(USB_KEYBOARD_TARGET)
# Enough RAM to exercise frames above 4 GiB.
TEST_MEM ?= 6G
# The tests boot the image with /test fixtures and check this marker.
TEST_CMDLINE := loglevel=info saeos.test=boot
QEMU_TEST := INITRAMFS=$(INITRAMFS_TEST_IMAGE) CMDLINE='$(TEST_CMDLINE)' ./scripts/run-qemu-test.sh
# Every QEMU test runs one of these (options after the kernel go to QEMU).
BIOS_TEST_IMAGE := ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) $(ACCEL_ARGS)
UEFI_TEST_IMAGE := ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(ACCEL_ARGS)

.PHONY: check-std-lock userspace initramfs initramfs-test all bios uefi asm asm-bios asm-uefi run run-uefi run-debug run-uefi-debug debug debug-uefi gdb gdb-uefi symbolize check menuconfig defconfig tinyconfig olddefconfig savedefconfig
.PHONY: net-test net-peer-test tcp-test prep-sshd run-sshd ssh-dev-image ssh-test rng-test storage-test storage-bench mkdisk ensure-disk usb-keyboard-test usb-keyboard-iso
.PHONY: netboot netboot-serve netboot-test
.PHONY: fb-multi-test modeset-test gpu-modeset-test virtio-gpu-virgl-test
.PHONY: dev-gpu dev-gpu-bios
.PHONY: authors
.PHONY: headers_check headers_install clean distclean mrproper nix-gc fmt-check clippy host-test kani kani-mapping kani-buddy verus-check lean-check verify mm-test miri mm-stress mm-stress-uefi mm-guard-test fault-test panic-lock-test boot-test iommu-test vfio-test smp-test smp-stress user-test sound-test fb-test virtio-gpu-test badapple-test badapple-data iso iso-test test help

all: bios

# User programs, built for the SaeOS target (userspace/x86_64-saeos.json:
# static, SSE, linked with userspace/user.ld) with core and alloc built from
# source; installed by initramfs.toml. Each must be a static executable
# whose entry point is in its executable segment.
USER_PROGRAMS := hello usertest init getty login sh sshd coreutils
# The executables they produce (checked, and installed by initramfs.toml).
USER_BINARIES := sysctl hello usertest init getty login sh sshd ls cat echo mkdir rm mv ln mount umount sync stat id true false clear chvt chsh su lspci sleep play fbinfo fbtest modetest badapple ping ip curl
USER_TARGET := userspace/x86_64-saeos.json
USER_BUILD = cargo build --release -Zjson-target-spec \
	-Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem \
	--target $(USER_TARGET)
userspace:
	$(USER_BUILD) $(addprefix -p ,$(USER_PROGRAMS))
	@for program in $(USER_BINARIES); do \
		./scripts/check-user-elf.sh target/x86_64-saeos/release/$$program || exit 1; \
	done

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

run-sshd:
	$(MAKE) run-debug SSHD=true

bios: olddefconfig
	nix build path:.#bios

uefi: olddefconfig
	nix build path:.#uefi

asm: asm-bios asm-uefi

asm-bios: olddefconfig
	cargo rustc -p $(KERNEL) \
		--target $(BIOS_TARGET) \
		$(FEATURE_ARGS) \
		-- \
		--emit=asm

asm-uefi: olddefconfig
	cargo rustc -p $(KERNEL) \
		--target $(UEFI_TARGET) \
		$(FEATURE_ARGS) \
		-- \
		--emit=asm

ifeq ($(GNU_CORE_UTILS_ENABLED),)
run: olddefconfig $(DISK_DEP)
	CMDLINE='$(CMDLINE)' nix run path:.#bios -- -m $(RUN_MEM) $(ACCEL_ARGS) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)

run-uefi: olddefconfig $(DISK_DEP)
	CMDLINE='$(CMDLINE)' nix run path:.#uefi -- -m $(RUN_MEM) $(ACCEL_ARGS) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)
else
run: olddefconfig initramfs-gnu $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS)
	INITRAMFS=$(INITRAMFS_GNU_IMAGE) CMDLINE='$(CMDLINE)' ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) -m $(RUN_MEM) $(ACCEL_ARGS) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)

run-uefi: olddefconfig initramfs-gnu $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS)
	INITRAMFS=$(INITRAMFS_GNU_IMAGE) CMDLINE='$(CMDLINE)' ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi -m $(RUN_MEM) $(ACCEL_ARGS) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)
endif

run-debug: olddefconfig $(DEBUG_INITRAMFS) $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS)
	$(DEBUG_BOOT_ENV) $(DEBUG_RUNNER) ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) -m $(RUN_MEM) $(ACCEL_ARGS) $(DEBUG_CPU) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)

run-uefi-debug: olddefconfig $(DEBUG_INITRAMFS) $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS)
	$(DEBUG_BOOT_ENV) $(DEBUG_RUNNER) ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi -m $(RUN_MEM) $(ACCEL_ARGS) $(DEBUG_CPU) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)

# Start a shared root shell so every framebuffer can be opened immediately.
GPU_DISPLAY ?= sdl,gl=core
GPU_DEV_FEATURES := virtio-gpu-virgl,bochs-vbe,procfs,serial,keyboard
GPU_DEV_BOOT_ENV = INITRAMFS=$(INITRAMFS_IMAGE) CMDLINE='saeos.tty=shared init=/bin/sh $(CMDLINE)'
GPU_DEV_ARGS = -m $(RUN_MEM) $(ACCEL_ARGS) -display '$(GPU_DISPLAY)' $(VIRGL_GPU) $(QEMU_ARGS) $(SOUND_ARGS) $(DISK_ARGS)

dev-gpu: olddefconfig initramfs $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS) --features $(GPU_DEV_FEATURES),framebuffer
	$(GPU_DEV_BOOT_ENV) ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(GPU_DEV_ARGS)

dev-gpu-bios: olddefconfig initramfs $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS) --features $(GPU_DEV_FEATURES),vga-text
	$(GPU_DEV_BOOT_ENV) ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) $(GPU_DEV_ARGS)

# Start QEMU halted with a GDB stub on :1234, then attach with `make gdb`
# (or `make gdb-uefi`) from a second terminal.
debug: olddefconfig $(INITRAMFS_TARGET) $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS)
	$(BOOT_ENV) ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) -s -S -no-shutdown -m $(RUN_MEM) $(ACCEL_ARGS) $(DISK_ARGS) $(QEMU_ARGS)

debug-uefi: olddefconfig $(INITRAMFS_TARGET) $(DISK_DEP)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS)
	$(BOOT_ENV) ./scripts/runner-uefi-x86_64.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi -s -S -no-shutdown -m $(RUN_MEM) $(ACCEL_ARGS) $(DISK_ARGS) $(QEMU_ARGS)

gdb:
	gdb -x scripts/gdbinit target/$(BIOS_TARGET)/debug/$(KERNEL)

gdb-uefi:
	gdb -x scripts/gdbinit-uefi

# Resolve the backtrace in a saved log: make symbolize LOG=crash.log
symbolize:
	./scripts/symbolize.sh $(LOG)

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
test: host-test miri crypto-test boot-test iommu-test user-test net-peer-test tcp-test ssh-test rng-test usb-keyboard-test sound-test fb-test virtio-gpu-test fb-multi-test modeset-test badapple-test iso-test mm-guard-test fault-test panic-lock-test

# Each target boots twice: on QEMU's default CPU, and with -cpu max, where
# SMEP/SMAP exist and the user-memory test checks they are enforced.
SMAP_EXPECT := QEMU_TEST_EXPECT="uaccess smap=true smep=true"
# The boot test also checks PCI enumeration: an AC'97 sound card is added,
# and the q35 runs put it behind a PCI-to-PCI bridge (bus 1). QEMU's edu
# teaching device tests DMA buffers and MSI; its full DMA mask makes it use
# the address it is given, untruncated.
EDU := edu,dma_mask=0xffffffffffffffff
PCI_TEST_DEVICES := -device AC97 -device $(EDU)
Q35_TEST := INITRAMFS=$(INITRAMFS_TEST_IMAGE) CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35' ./scripts/run-qemu-test.sh
Q35_DEVICES := -machine q35 -device pci-bridge,id=br1,chassis_nr=1,bus=pcie.0 -device AC97,bus=br1 -device $(EDU),bus=pcie.0
boot-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),boot-test
	$(QEMU_TEST) $(BIOS_TEST_IMAGE) -m $(TEST_MEM) $(PCI_TEST_DEVICES)
	$(SMAP_EXPECT) $(QEMU_TEST) $(BIOS_TEST_IMAGE) -m $(TEST_MEM) -cpu max $(PCI_TEST_DEVICES)
	$(Q35_TEST) $(BIOS_TEST_IMAGE) -m $(TEST_MEM) $(Q35_DEVICES)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),boot-test
	$(QEMU_TEST) $(UEFI_TEST_IMAGE) -m $(TEST_MEM) $(PCI_TEST_DEVICES)
	$(SMAP_EXPECT) $(QEMU_TEST) $(UEFI_TEST_IMAGE) -m $(TEST_MEM) -cpu max $(PCI_TEST_DEVICES)
	$(Q35_TEST) $(UEFI_TEST_IMAGE) -m $(TEST_MEM) $(Q35_DEVICES)

# IOMMU DMA & Interrupt Remapping tests on QEMU Q35: Intel VT-d (DMAR + QI + IR +
# x2APIC EIM + Device-TLB ATS) and AMD-Vi (IVRS + IR + x2APIC XT + Device-TLB ATS),
# strict isolation + fault trapping + 2 MiB & 1 GiB huge pages + scatter-gather +
# zero-copy StreamingDma + MSI-X + SMP IRQ affinity + multi-domain locking +
# MCFG ECAM + HPET scopes, ats=off, x2apic=off, intremap=off, passthrough, and off (BIOS + UEFI).
IOMMU_Q35_BRIDGED := -device pci-bridge,id=br1,chassis_nr=1,bus=pcie.0 -device AC97,bus=br1 -device edu,dma_mask=0xfffffffff,bus=pcie.0 -device pcie-root-port,id=rp1,bus=pcie.0 -object rng-random,id=hostrng,filename=/dev/urandom -device virtio-rng-pci,rng=hostrng,disable-legacy=on,ats=on,iommu_platform=on,bus=rp1
IOMMU_VTD_DEVICES := -cpu max -machine q35,kernel-irqchip=split -device intel-iommu,intremap=on,eim=on,device-iotlb=on $(IOMMU_Q35_BRIDGED)
IOMMU_AMD_DEVICES := -cpu max -machine q35,kernel-irqchip=split -device amd-iommu,intremap=on,dma-remap=on,xtsup=on,device-iotlb=on $(IOMMU_Q35_BRIDGED)
IOMMU_RUN = INITRAMFS=$(INITRAMFS_TEST_IMAGE) ./scripts/run-qemu-test.sh
iommu-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),boot-test
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.test.iommu=intel-vtd saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=on saeos.test.iommu.ats=on saeos.test.iommu.1g=on' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m 6G -smp 4 $(IOMMU_VTD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.test.iommu=amd-vi saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=on saeos.test.iommu.ats=on saeos.test.iommu.1g=on' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m 6G -smp 4 $(IOMMU_AMD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.iommu.ats=off saeos.test.iommu=intel-vtd saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=on saeos.test.iommu.ats=off' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m $(TEST_MEM) $(IOMMU_VTD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.x2apic=off saeos.test.iommu=intel-vtd saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=off' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m $(TEST_MEM) $(IOMMU_VTD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.iommu.intremap=off saeos.test.iommu=intel-vtd saeos.test.iommu.intremap=off saeos.test.iommu.x2apic=off' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m $(TEST_MEM) -smp 4 $(IOMMU_VTD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.iommu=passthrough saeos.test.iommu=passthrough saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=on' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m $(TEST_MEM) $(IOMMU_VTD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.iommu=off saeos.test.iommu=off saeos.test.iommu.intremap=off saeos.test.iommu.x2apic=off' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m $(TEST_MEM) $(IOMMU_AMD_DEVICES)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),boot-test
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.test.iommu=intel-vtd saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=on saeos.test.iommu.ats=on saeos.test.iommu.1g=on' $(IOMMU_RUN) $(UEFI_TEST_IMAGE) -m 6G -smp 4 $(IOMMU_VTD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.test.iommu=amd-vi saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=on saeos.test.iommu.ats=on saeos.test.iommu.1g=on' $(IOMMU_RUN) $(UEFI_TEST_IMAGE) -m 6G -smp 4 $(IOMMU_AMD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.x2apic=off saeos.test.iommu=intel-vtd saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=off' $(IOMMU_RUN) $(UEFI_TEST_IMAGE) -m $(TEST_MEM) $(IOMMU_VTD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.iommu.intremap=off saeos.test.iommu=intel-vtd saeos.test.iommu.intremap=off saeos.test.iommu.x2apic=off' $(IOMMU_RUN) $(UEFI_TEST_IMAGE) -m $(TEST_MEM) -smp 4 $(IOMMU_VTD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.iommu=passthrough saeos.test.iommu=passthrough saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=on' $(IOMMU_RUN) $(UEFI_TEST_IMAGE) -m $(TEST_MEM) $(IOMMU_VTD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.iommu=off saeos.test.iommu=off saeos.test.iommu.intremap=off saeos.test.iommu.x2apic=off' $(IOMMU_RUN) $(UEFI_TEST_IMAGE) -m $(TEST_MEM) $(IOMMU_AMD_DEVICES)

# VFIO-lite userspace PCI passthrough (/dev/vfio) tests on QEMU Q35:
# explicit-IOVA (>4 GiB) DMA, remapped MSI IRQ delivery via poll/read,
# uncacheable BAR mmap, CoW-safe user page pinning, hardware DMA fault
# quarantine + FLR recovery, crash teardown + rebind, and no-IOMMU rejection
# across Intel VT-d (BIOS + UEFI) and AMD-Vi (BIOS).
vfio-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	CMDLINE='init=/test/bin/usertest -- vfio' QEMU_TEST_EXPECT='usertest: vfio PASS' $(USER_TEST_RUN) $(BIOS_TEST_IMAGE) -m 6G -smp 4 $(IOMMU_VTD_DEVICES)
	CMDLINE='init=/test/bin/usertest -- vfio' QEMU_TEST_EXPECT='usertest: vfio PASS' $(USER_TEST_RUN) $(BIOS_TEST_IMAGE) -m 6G -smp 4 $(IOMMU_AMD_DEVICES)
	CMDLINE='saeos.iommu=off init=/test/bin/usertest -- vfio no-iommu' QEMU_TEST_EXPECT='usertest: vfio no-iommu PASS' $(USER_TEST_RUN) $(BIOS_TEST_IMAGE) -m 2G -smp 4 $(IOMMU_AMD_DEVICES)
	CMDLINE='saeos.iommu.intremap=off init=/test/bin/usertest -- vfio no-ir' QEMU_TEST_EXPECT='usertest: vfio no-ir PASS' $(USER_TEST_RUN) $(BIOS_TEST_IMAGE) -m 2G -smp 4 $(IOMMU_VTD_DEVICES)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	CMDLINE='init=/test/bin/usertest -- vfio' QEMU_TEST_EXPECT='usertest: vfio PASS' $(USER_TEST_RUN) $(UEFI_TEST_IMAGE) -m 6G -smp 4 $(IOMMU_VTD_DEVICES)

# Symmetric Multiprocessing (SMP) tests across BIOS and UEFI: 4-CPU bring-up,
# parallel task execution, cross-CPU WaitQueue wakeups, synchronous TLB
# shootdowns, x2APIC + Intel VT-d / AMD-Vi under -smp 4, saeos.smp=off,
# saeos.smp.maxcpus=2, and Ring 3 usertest on 4 CPUs.
smp-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),boot-test
	CMDLINE='$(TEST_CMDLINE) saeos.test.smp=4' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m $(TEST_MEM) -smp 4 $(PCI_TEST_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.smp=off saeos.test.smp=1' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m 512M -smp 4 $(PCI_TEST_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.smp.maxcpus=2 saeos.test.smp=2' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m 512M -smp 4 $(PCI_TEST_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.test.iommu=intel-vtd saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=on saeos.test.smp=4' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m 6G -smp 4 $(IOMMU_VTD_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.test.iommu=amd-vi saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=on saeos.test.smp=4' $(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m 6G -smp 4 $(IOMMU_AMD_DEVICES)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	CMDLINE='init=/test/bin/usertest' QEMU_TEST_EXPECT="$$(printf 'usertest: direction flag kept across interrupts\nusertest: PASS\nuser-mode preemptions: [1-9]')" $(USER_TEST_RUN) $(BIOS_TEST_IMAGE) -m 2G -smp 4
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),boot-test
	CMDLINE='$(TEST_CMDLINE) saeos.test.smp=4' $(IOMMU_RUN) $(UEFI_TEST_IMAGE) -m $(TEST_MEM) -smp 4 $(PCI_TEST_DEVICES)
	CMDLINE='$(TEST_CMDLINE) saeos.test.pci=q35 saeos.test.iommu=intel-vtd saeos.test.iommu.intremap=on saeos.test.iommu.x2apic=on saeos.test.smp=4' $(IOMMU_RUN) $(UEFI_TEST_IMAGE) -m 6G -smp 4 $(IOMMU_VTD_DEVICES)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	CMDLINE='init=/test/bin/usertest' QEMU_TEST_EXPECT="$$(printf 'usertest: direction flag kept across interrupts\nusertest: PASS\nuser-mode preemptions: [1-9]')" $(USER_TEST_RUN) $(UEFI_TEST_IMAGE) -m 2G -smp 4

# Dedicated multi-core SMP stress & race-hunting suite across odd/high core
# counts (KVM + MTTCG + UEFI >4 GiB + Ring 3 parallel fork/COW/FPU/mmap).
SMP_STRESS_CPUS ?= 2 3 4 7 8 16
SMP_STRESS_ROUNDS ?= 3
SMP_STRESS_SEED ?= 0x5ae0554d50000001
smp-stress: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),boot-test
	@set -eu; \
	for n in $(SMP_STRESS_CPUS); do \
		echo "==> smp-stress BIOS KVM -smp $$n (rounds=$(SMP_STRESS_ROUNDS), seed=$(SMP_STRESS_SEED))"; \
		CMDLINE="loglevel=info saeos.test=smp-stress saeos.test.smp=$$n saeos.test.smp.rounds=$(SMP_STRESS_ROUNDS) saeos.test.smp.seed=$(SMP_STRESS_SEED)" \
			$(IOMMU_RUN) $(BIOS_TEST_IMAGE) -m 2G -smp $$n -device $(EDU); \
	done
	CMDLINE='loglevel=info saeos.test=smp-stress saeos.test.smp=3 saeos.test.smp.rounds=1 saeos.test.smp.seed=$(SMP_STRESS_SEED)' $(IOMMU_RUN) ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) -accel tcg,thread=multi -m 1G -smp 3 -device $(EDU)
	CMDLINE='loglevel=info saeos.test=smp-stress saeos.test.smp=4 saeos.test.smp.rounds=1 saeos.test.smp.seed=$(SMP_STRESS_SEED)' $(IOMMU_RUN) ./scripts/runner-bios-x86_64.sh target/$(BIOS_TARGET)/debug/$(KERNEL) -accel tcg,thread=multi -m 1G -smp 4 -device $(EDU)
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	CMDLINE='init=/test/bin/usertest -- smp-stress' QEMU_TEST_EXPECT='usertest: smp-stress PASS' $(USER_TEST_RUN) $(BIOS_TEST_IMAGE) -m 2G -smp 4
	CMDLINE='init=/test/bin/usertest -- smp-stress' QEMU_TEST_EXPECT='usertest: smp-stress PASS' $(USER_TEST_RUN) $(BIOS_TEST_IMAGE) -m 2G -smp 8
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),boot-test
	CMDLINE='loglevel=info saeos.test=smp-stress saeos.test.smp=4 saeos.test.smp.rounds=$(SMP_STRESS_ROUNDS) saeos.test.smp.seed=$(SMP_STRESS_SEED)' $(IOMMU_RUN) $(UEFI_TEST_IMAGE) -m 6G -smp 4 -device $(EDU)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	CMDLINE='init=/test/bin/usertest -- smp-stress' QEMU_TEST_EXPECT='usertest: smp-stress PASS' $(USER_TEST_RUN) $(UEFI_TEST_IMAGE) -m 6G -smp 4

mm-stress: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),boot-test,mm-stress,mm-allocator-stats,paging-debug
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) CMDLINE='$(TEST_CMDLINE)' ./scripts/run-mm-stress.sh $(BIOS_TEST_IMAGE) -m 16G $(PCI_TEST_DEVICES)

mm-stress-uefi: initramfs-test
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),boot-test,mm-stress,mm-allocator-stats,paging-debug
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) CMDLINE='$(TEST_CMDLINE)' ./scripts/run-mm-stress.sh $(UEFI_TEST_IMAGE) -m 16G $(PCI_TEST_DEVICES)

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

# IPv4 client regressions use the emulated 82540EM and an isolated user network.
NET_NIC := -device e1000,netdev=saenet,mac=52:54:00:12:34:56
NET_USER := -netdev user,id=saenet,restrict=on,ipv6=off $(NET_NIC)
# Slirp omits the gateway and DNS options when restrict=on.
NET_DHCP := -netdev user,id=saenet,ipv6=off $(NET_NIC)
NET_STATIC := net=static net.addr=10.0.2.15/24 net.gateway=10.0.2.2
NET_INIT := init=/test/bin/usertest -- net
NET_EXPECT := usertest: net PASS

define net_tests
	CMDLINE='$(NET_STATIC) $(NET_INIT) static' QEMU_TEST_EXPECT="$$(printf '3 packets transmitted, 3 received\n$(NET_EXPECT)')" $(USER_TEST_RUN) $(1) -m 2G $(NET_USER)
	CMDLINE='$(NET_INIT) dhcp' QEMU_TEST_EXPECT="$$(printf '3 packets transmitted, 3 received\n$(NET_EXPECT)')" $(USER_TEST_RUN) $(1) -m 2G $(NET_DHCP)
	CMDLINE='$(NET_STATIC) $(NET_INIT) timeout' QEMU_TEST_EXPECT="$$(printf '1 packets transmitted, 0 received\n$(NET_EXPECT)')" $(USER_TEST_RUN) $(1) -m 2G $(NET_USER)
endef

net-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,e1000
	$(call net_tests,$(BIOS_TEST_IMAGE))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,e1000
	$(call net_tests,$(UEFI_TEST_IMAGE))

# The DNS fixture uses a private inherited socket, with no external resolver.
define net_peer_test
	CMDLINE='net=static net.addr=192.0.2.15/24 net.dns=192.0.2.53 $(NET_INIT) $(or $(2),hostname)' \
	    QEMU_TEST_TIMEOUT=25 QEMU_TEST_EXPECT="$$(printf 'PING ping[.]test [(]192[.]0[.]2[.]2[)]\n1 packets transmitted, 1 received\n$(NET_EXPECT)$(if $(2),\nusertest: rng ready)')" \
	    INITRAMFS=$(INITRAMFS_TEST_IMAGE) python3 ./scripts/net-peer.py ./scripts/run-qemu-test.sh $(1) -m 2G $(or $(3),-cpu max)
endef

net-peer-test: net-test
	$(call net_peer_test,$(BIOS_TEST_IMAGE))
	$(call net_peer_test,$(UEFI_TEST_IMAGE))

# A local HTTP server and a localhost-only forwarding rule exercise both TCP directions.
define tcp_test
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) python3 ./scripts/tcp-test.py ./scripts/run-qemu-test.sh $(1) -m 2G $(or $(2),-cpu max)
endef

tcp-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,e1000
	$(call tcp_test,$(BIOS_TEST_IMAGE))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,e1000
	$(call tcp_test,$(UEFI_TEST_IMAGE))

ssh-test: initramfs-test
	python3 scripts/test_ssh_probe.py
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,e1000
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) python3 ./scripts/ssh-test.py $(BIOS_TEST_IMAGE)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,e1000
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) python3 ./scripts/ssh-test.py $(UEFI_TEST_IMAGE)

RNG_NO_CPU := -cpu max$(COMMA)-rdrand
RNG_VIRTIO := $(RNG_NO_CPU) -object rng-random$(COMMA)id=hostrng$(COMMA)filename=/dev/urandom -device virtio-rng-pci$(COMMA)rng=hostrng$(COMMA)disable-legacy=on

define rng_tests
	CMDLINE='init=/test/bin/usertest -- rng' QEMU_TEST_TIMEOUT=25 QEMU_TEST_EXPECT='usertest: rng ready' $(USER_TEST_RUN) $(1) -m 2G -cpu max -nic none
	$(call net_peer_test,$(1),hostname-rng,$(RNG_VIRTIO))
	$(call tcp_test,$(1),$(RNG_VIRTIO))
	CMDLINE='$(NET_INIT) dhcp-no-rng' QEMU_TEST_TIMEOUT=25 QEMU_TEST_EXPECT="$$(printf 'usertest: rng unavailable\n3 packets transmitted, 3 received\n$(NET_EXPECT)')" $(USER_TEST_RUN) $(1) -m 2G $(RNG_NO_CPU) $(NET_DHCP)
endef

rng-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,e1000,virtio-rng
	$(call rng_tests,$(BIOS_TEST_IMAGE))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,e1000,virtio-rng
	$(call rng_tests,$(UEFI_TEST_IMAGE))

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

# Create a GPT-partitioned 4 KiB EXT2 playground disk (`DISK=target/disk.img`, mounted on /mnt/virtio via /etc/fstab).
ensure-disk:
	@if [ -n "$(DISK_ENABLED)" ] && [ ! -f "$(DISK_ENABLED)" ]; then \
		$(MAKE) mkdisk DISK='$(DISK_ENABLED)' DISK_SIZE='$(DISK_SIZE)'; \
	fi

mkdisk:
	python3 -c 'import struct, zlib, subprocess, os; img = "$(or $(DISK_ENABLED),target/disk.img)"; size_str = "$(DISK_SIZE)"; mult = {"K":1024,"M":1024**2,"G":1024**3}; n = int(size_str[:-1])*mult[size_str[-1].upper()] if size_str[-1].upper() in mult else int(size_str); total_lba = n // 512; first_lba = 2048; last_lba = total_lba - 2049; os.makedirs(os.path.dirname(img) or ".", exist_ok=True); open(img, "wb").truncate(total_lba * 512); entries = bytearray(128*128); entries[0:16] = bytes([0xAF,0x3D,0xC6,0x0F,0x83,0x84,0x72,0x47,0x8E,0x79,0x3D,0x69,0xD8,0x47,0x7D,0xE4]); entries[16] = 1; struct.pack_into("<QQ", entries, 32, first_lba, last_lba); ecrc = zlib.crc32(entries) & 0xffffffff; hdr = bytearray(512); hdr[0:8] = b"EFI PART"; struct.pack_into("<II", hdr, 8, 0x00010000, 92); struct.pack_into("<QQQQ", hdr, 24, 1, total_lba - 1, 34, total_lba - 34); struct.pack_into("<QIII", hdr, 72, 2, 128, 128, ecrc); hcrc = zlib.crc32(hdr[:92]) & 0xffffffff; struct.pack_into("<I", hdr, 16, hcrc); f = open(img, "r+b"); f.seek(512); f.write(hdr); f.seek(1024); f.write(entries); f.close(); subprocess.run(["mkfs.ext2", "-F", "-b", "4096", "-E", f"offset={first_lba*512},root_owner=1000:1000", "-q", img, str((last_lba - first_lba + 1)//8)], check=True); print(f"Created GPT EXT2 disk: {img} ({size_str})")'

# Sound: usertest plays tones on each sound card while QEMU records what
# the card outputs; check-wav.py then requires each tone, in order, at its
# pitch, unbroken (see the script). A wrong sample rate shows as a wrong
# pitch, a lost period as a phase jump.
SOUND_TONES := 440:1 440:0.5 1000:0.5 880:0.15 550:0.15 660:0.5
SOUND_RUN = CMDLINE='init=/test/bin/usertest -- sound' QEMU_TEST_EXPECT="usertest: sound PASS" \
	QEMU_TEST_POSTCHECK="./scripts/check-wav.py $(2) $(SOUND_TONES)" $(USER_TEST_RUN) $(1) -m 2G \
	-audiodev wav,id=snd,path=$(2) $(3)
# Each card on both boot paths; HD Audio on q35 too (the ICH9 controller).
Q35_HDA_DEVICES = -machine q35 -device ich9-intel-hda -device hda-output$(COMMA)audiodev=snd
sound-test: initramfs-test
	./scripts/check-wav.py --self-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	$(call SOUND_RUN,$(BIOS_TEST_IMAGE),target/sound-bios-ac97.wav,$(AC97_DEVICES))
	$(call SOUND_RUN,$(BIOS_TEST_IMAGE),target/sound-bios-hda.wav,$(HDA_DEVICES))
	$(call SOUND_RUN,$(BIOS_TEST_IMAGE),target/sound-bios-q35-hda.wav,$(Q35_HDA_DEVICES))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	$(call SOUND_RUN,$(UEFI_TEST_IMAGE),target/sound-uefi-ac97.wav,$(AC97_DEVICES))
	$(call SOUND_RUN,$(UEFI_TEST_IMAGE),target/sound-uefi-hda.wav,$(HDA_DEVICES))

# Framebuffer: usertest draws on /dev/fb0 (and a forked child through the
# inherited mapping, and a row with write()); QEMU screendumps taken at
# its markers must show that picture pixel for pixel, then the console
# back once it lets go (on BIOS: VGA text mode again, 720x400, with its
# font). BIOS gets Bochs VBE at exactly 960x720, UEFI the firmware's GOP
# mode.
FB_RUN = CMDLINE='saeos.tty=shared init=/test/bin/usertest -- fb $(3)' QEMU_TEST_EXPECT="$$(printf '%s\n' $(5) 'usertest: fb PASS')" \
	QEMU_TEST_SCREENDUMPS="$$(printf 'usertest: fb ready|%s\nusertest: fb released|%s' $(abspath $(2))-drawn.ppm $(abspath $(2))-console.ppm)" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py drawn $(2)-drawn.ppm $(3) && ./scripts/check-screen.py console $(2)-console.ppm $(4)" \
	$(USER_TEST_RUN) $(1) -m 2G
fb-test: initramfs-test
	./scripts/check-screen.py --self-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	$(call FB_RUN,$(BIOS_TEST_IMAGE),target/fb-bios,960x720,720x400)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	$(call FB_RUN,$(UEFI_TEST_IMAGE),target/fb-uefi,,,'Using firmware GOP framebuffer')

# Bad Apple's player on a generated clip (a square moving for 2 s, then a
# known last frame, over a 440 Hz tone): every frame drawn, under 100 ms
# behind the sound (`--check`), the last frame on screen pixel for pixel,
# and the tone recorded whole.
BADAPPLE_RUN = CMDLINE='init=/bin/badapple -- /test/clip.bav /test/clip.wav --check' \
	QEMU_TEST_EXPECT="$$(printf 'badapple: 61 frames\nbadapple: done')" \
	QEMU_TEST_SCREENDUMPS="badapple: done|$(abspath $(2))-final.ppm$(if $(3),|saeos-gpu)" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py bav-final $(2)-final.ppm && ./scripts/check-wav.py $(2).wav 440:2" \
	$(USER_TEST_RUN) $(1) -m 2G -audiodev wav,id=snd,path=$(2).wav $(AC97_DEVICES) $(3)
badapple-test: initramfs-test
	./scripts/bav.py --self-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	$(call BADAPPLE_RUN,$(BIOS_TEST_IMAGE),target/badapple-bios)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	$(call BADAPPLE_RUN,$(UEFI_TEST_IMAGE),target/badapple-uefi)

# VirtIO uses its own scanout while the standard VGA/GOP console keeps drawing.
VIRTIO_GPU := -vga std -device virtio-gpu-pci$(COMMA)id=saeos-gpu$(COMMA)disable-legacy=on$(COMMA)xres=1024$(COMMA)yres=768
GPU_TARGET = $(abspath $(2))
GPU_FB_RUN = CMDLINE='saeos.tty=shared init=/test/bin/usertest -- fb-virtio' QEMU_TEST_EXPECT='usertest: fb PASS' \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' 'usertest: fb console baseline|$(GPU_TARGET)-console-before.ppm' \
		'usertest: fb ready|$(GPU_TARGET)-console-during.ppm' 'usertest: fb ready|$(GPU_TARGET)-drawn.ppm|saeos-gpu' \
		'usertest: fb released|$(GPU_TARGET)-released.ppm|saeos-gpu' 'usertest: fbtest picture|$(GPU_TARGET)-fbtest.ppm|saeos-gpu')" \
	QEMU_TEST_POSTCHECK="cmp $(2)-drawn.ppm $(2)-released.ppm && \
		./scripts/check-screen.py drawn $(2)-drawn.ppm 1024x768 && \
		./scripts/check-screen.py fbtest $(2)-fbtest.ppm 1024x768 && \
		./scripts/check-screen.py console-active $(2)-console-during.ppm $(2)-console-before.ppm" \
	$(USER_TEST_RUN) $(1) -m 2G $(VIRTIO_GPU)

virtio-gpu-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	$(call GPU_FB_RUN,$(BIOS_TEST_IMAGE),target/virtio-gpu-bios)
	$(call BADAPPLE_RUN,$(BIOS_TEST_IMAGE),target/virtio-badapple-bios,$(VIRTIO_GPU))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,virtio-gpu
	$(call GPU_FB_RUN,$(UEFI_TEST_IMAGE),target/virtio-gpu-uefi)
	$(call BADAPPLE_RUN,$(UEFI_TEST_IMAGE),target/virtio-badapple-uefi,$(VIRTIO_GPU))

# Fixed PCI slots and distinct modes let the guest verify which node maps to which card.
MULTI_GPU_A_DEVICE := -device virtio-gpu-pci,id=saeos-gpu-a,addr=0x05,disable-legacy=on,xres=1024,yres=768
MULTI_GPU_A := -vga std -nic none $(MULTI_GPU_A_DEVICE)
MULTI_GPU_B = -device virtio-gpu$(1)-pci,id=saeos-gpu-b,addr=0x06,disable-legacy=on,xres=800,yres=600
MULTI_FB_TEST = saeos.tty=shared init=/test/bin/usertest
MULTI_FB_PASS := usertest: fb-multi PASS
MULTI_FB_READY := usertest: fb-multi both open
MULTI_FB_CLOSED := usertest: fb-multi A closed

define MULTI_FB_RUNS
	CMDLINE='$(MULTI_FB_TEST) -- fb-multi' QEMU_TEST_EXPECT='$(MULTI_FB_PASS)' \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' \
		'usertest: fb-multi console baseline|$(abspath $(2))-console-before.ppm' \
		'$(MULTI_FB_READY)|$(abspath $(2))-console-during.ppm' \
		'$(MULTI_FB_READY)|$(abspath $(2))-a.ppm|saeos-gpu-a' \
		'$(MULTI_FB_READY)|$(abspath $(2))-b.ppm|saeos-gpu-b' \
		'$(MULTI_FB_CLOSED)|$(abspath $(2))-a-closed.ppm|saeos-gpu-a' \
		'$(MULTI_FB_CLOSED)|$(abspath $(2))-b-updated.ppm|saeos-gpu-b' \
		'usertest: fb-multi fbtest B|$(abspath $(2))-fbtest-b.ppm|saeos-gpu-b')" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py solid $(2)-a.ppm 1024x768 ff0000 && \
		./scripts/check-screen.py solid $(2)-b.ppm 800x600 0000ff && \
		cmp $(2)-a.ppm $(2)-a-closed.ppm && ./scripts/check-screen.py solid $(2)-b-updated.ppm 800x600 00ff00 && \
		./scripts/check-screen.py fbtest $(2)-fbtest-b.ppm 800x600 && \
		./scripts/check-screen.py console-active $(2)-console-during.ppm $(2)-console-before.ppm" \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.fb=00:06.0 -- fb-multi swap' QEMU_TEST_EXPECT='$(MULTI_FB_PASS)' \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.fb=boot -- fb-multi boot' QEMU_TEST_EXPECT='$(MULTI_FB_PASS)' \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.fb=00:1f.7 saeos.test.fb-fail=00:05.0 -- fb-multi fault' \
	QEMU_TEST_EXPECT="$$(printf '%s\n' 'fb: saeos.fb=00:1f.7 unavailable' 'invalid VirtIO GPU completion descriptor or length' '$(MULTI_FB_PASS)')" \
	QEMU_TEST_SCREENDUMPS='$(MULTI_FB_CLOSED)|$(abspath $(2))-b-after-fault.ppm|saeos-gpu-b' \
	QEMU_TEST_POSTCHECK='./scripts/check-screen.py solid $(2)-b-after-fault.ppm 800x600 00ff00' \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
endef

fb-multi-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	$(call MULTI_FB_RUNS,$(BIOS_TEST_IMAGE),target/fb-multi-bios)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,virtio-gpu
	$(call MULTI_FB_RUNS,$(UEFI_TEST_IMAGE),target/fb-multi-uefi)

MODESET_PASS := usertest: modeset PASS

define MODESET_RUNS
	CMDLINE='$(MULTI_FB_TEST) -- modeset' QEMU_TEST_EXPECT='$(MODESET_PASS)' \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' \
		'usertest: modeset wide red|$(abspath $(2))-red.ppm|saeos-gpu-a' \
		'usertest: modeset wide red|$(abspath $(2))-other-blue.ppm|saeos-gpu-b' \
		'usertest: modeset invalid preserved|$(abspath $(2))-invalid.ppm|saeos-gpu-a' \
		'usertest: modeset wide green|$(abspath $(2))-green.ppm|saeos-gpu-a' \
		'usertest: modeset wide green|$(abspath $(2))-other-green.ppm|saeos-gpu-b' \
		'usertest: modeset small yellow|$(abspath $(2))-yellow.ppm|saeos-gpu-a' \
		'usertest: modeset legacy restored|$(abspath $(2))-restored.ppm|saeos-gpu-a')" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py solid $(2)-red.ppm 1280x720 ff0000 && \
		./scripts/check-screen.py solid $(2)-other-blue.ppm 800x600 0000ff && \
		cmp $(2)-red.ppm $(2)-invalid.ppm && \
		./scripts/check-screen.py solid $(2)-green.ppm 1280x720 00ff00 && \
		./scripts/check-screen.py solid $(2)-other-green.ppm 800x600 00ff00 && \
		./scripts/check-screen.py solid $(2)-yellow.ppm 1024x768 ffff00 && \
		./scripts/check-screen.py solid $(2)-restored.ppm 1024x768 ffffff" \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.test.fb-fail=00:05.0 -- modeset fault' \
	QEMU_TEST_EXPECT="$$(printf '%s\n' 'invalid VirtIO GPU completion descriptor or length' '$(MODESET_PASS)')" \
	QEMU_TEST_SCREENDUMPS='usertest: modeset fault isolated|$(abspath $(2))-fault.ppm|saeos-gpu-b' \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py solid $(2)-fault.ppm 800x600 00ff00" \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
endef

modeset-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	$(call MODESET_RUNS,$(BIOS_TEST_IMAGE),target/modeset-bios)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,virtio-gpu
	$(call MODESET_RUNS,$(UEFI_TEST_IMAGE),target/modeset-uefi)

GPU_BATCH_A := -vga std -nic none -device '{"driver":"virtio-gpu-pci","id":"saeos-gpu-a","addr":"0x05","disable-legacy":"on","max_outputs":2,"outputs":[{"name":"Head A","xres":1024,"yres":768},{"name":"Head B","xres":800,"yres":600}]}'
GPU_BATCH_PASS := usertest: gpu modeset PASS

define GPU_BATCH_RUNS
	CMDLINE='$(MULTI_FB_TEST) saeos.test.gpu-delay=00:05.0 -- gpu-modeset' QEMU_TEST_EXPECT='$(GPU_BATCH_PASS)' \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' \
		'usertest: gpu modeset baseline|$(abspath $(2))-a-old.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset baseline|$(abspath $(2))-b-old.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset invalid preserved|$(abspath $(2))-a-invalid.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset invalid preserved|$(abspath $(2))-b-invalid.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset flipped|$(abspath $(2))-a-wide.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset flipped|$(abspath $(2))-b-new.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset restored|$(abspath $(2))-a-restored.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset restored|$(abspath $(2))-b-restored.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset one released|$(abspath $(2))-a-released.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset one released|$(abspath $(2))-b-still-drawing.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset async damage first|$(abspath $(2))-damage-first.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset async damage second|$(abspath $(2))-damage-second.ppm|saeos-gpu-a|0')" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py solid $(2)-a-old.ppm 1024x768 ff0000 && \
		./scripts/check-screen.py solid $(2)-b-old.ppm 800x600 0000ff && \
		cmp $(2)-a-old.ppm $(2)-a-invalid.ppm && cmp $(2)-b-old.ppm $(2)-b-invalid.ppm && \
		./scripts/check-screen.py solid $(2)-a-wide.ppm 1280x720 ffff00 && \
		./scripts/check-screen.py solid $(2)-b-new.ppm 800x600 00ff00 && \
		./scripts/check-screen.py solid $(2)-a-restored.ppm 1024x768 ffffff && \
		./scripts/check-screen.py solid $(2)-b-restored.ppm 800x600 0000ff && \
		cmp $(2)-a-restored.ppm $(2)-a-released.ppm && \
		./scripts/check-screen.py solid $(2)-b-still-drawing.ppm 800x600 ff00ff && \
		./scripts/check-screen.py split $(2)-damage-first.ppm 1280x720 204080 204080 ff0000 && \
		./scripts/check-screen.py split $(2)-damage-second.ppm 1280x720 112233 112233 00ff00" \
	$(USER_TEST_RUN) $(1) -m 2G $(GPU_BATCH_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.test.gpu-delay=00:05.0 saeos.test.gpu-fail=00:05.0 -- gpu-modeset fault' \
	QEMU_TEST_EXPECT="$$(printf '%s\n' 'invalid VirtIO GPU completion descriptor or length' '$(GPU_BATCH_PASS)')" \
	QEMU_TEST_SCREENDUMPS='usertest: gpu modeset fault isolated|$(abspath $(2))-other.ppm|saeos-gpu-b' \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py solid $(2)-other.ppm 800x600 9966ff" \
	$(USER_TEST_RUN) $(1) -m 2G $(GPU_BATCH_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.test.gpu-reserve-fail=00:05.0 -- gpu-modeset reserve' QEMU_TEST_EXPECT='$(GPU_BATCH_PASS)' \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' \
		'usertest: gpu modeset reserve preserved|$(abspath $(2))-a-reserve.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset reserve preserved|$(abspath $(2))-b-reserve.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset reserve retry|$(abspath $(2))-a-retry.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset reserve retry|$(abspath $(2))-b-retry.ppm|saeos-gpu-a|1')" \
	QEMU_TEST_POSTCHECK="cmp $(2)-a-restored.ppm $(2)-a-reserve.ppm && cmp $(2)-b-restored.ppm $(2)-b-reserve.ppm && \
		cmp $(2)-a-wide.ppm $(2)-a-retry.ppm && cmp $(2)-b-new.ppm $(2)-b-retry.ppm" \
	$(USER_TEST_RUN) $(1) -m 2G $(GPU_BATCH_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.fb=boot -- gpu-modeset boot' QEMU_TEST_EXPECT='$(GPU_BATCH_PASS)' \
	$(USER_TEST_RUN) $(1) -m 2G $(GPU_BATCH_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.fb=00:06.0 -- gpu-modeset pci' QEMU_TEST_EXPECT='$(GPU_BATCH_PASS)' \
	$(USER_TEST_RUN) $(1) -m 2G $(GPU_BATCH_A) $(call MULTI_GPU_B)
endef

gpu-modeset-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	$(call GPU_BATCH_RUNS,$(BIOS_TEST_IMAGE),target/gpu-modeset-bios)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,virtio-gpu
	$(call GPU_BATCH_RUNS,$(UEFI_TEST_IMAGE),target/gpu-modeset-uefi)

VIRGL_TEST_DISPLAY ?= sdl,gl=core
# Realize the GL console first for SDL and leave the default NIC slot free.
VIRGL_GPU := -vga none $(call MULTI_GPU_B,-gl) -device VGA,addr=0x04 $(MULTI_GPU_A_DEVICE)
VIRGL_RUN = CMDLINE='$(MULTI_FB_TEST) saeos.test.virgl -- fb-multi virgl' QEMU_TEST_DISPLAY='$(VIRGL_TEST_DISPLAY)' \
	QEMU_TEST_EXPECT="$$(printf '%s\n' 'virgl: 00:06.0 red and green readbacks PASS' '$(MULTI_FB_PASS)')" \
	$(USER_TEST_RUN) $(1) -m 2G -nic none $(VIRGL_GPU)

# QMP screendump can read the 2D surfaces. The GL scanout is a texture,
# so check the host's SET_SCANOUT trace alongside the guest's fenced commits.
define VIRGL_MODESET_RUN
	CMDLINE='$(MULTI_FB_TEST) saeos.test.virgl -- modeset virgl' QEMU_TEST_DISPLAY='$(VIRGL_TEST_DISPLAY)' \
	QEMU_TEST_EXPECT="$$(printf '%s\n' 'virgl: 00:06.0 red and green readbacks PASS' '$(MODESET_PASS)' \
		'virtio_gpu_cmd_set_scanout id 0, res 0x[3-9a-f][0-9a-f]*, w 1280, h 720' \
		'virtio_gpu_cmd_set_scanout id 0, res 0x[3-9a-f][0-9a-f]*, w 1024, h 768')" \
	$(USER_TEST_RUN) $(1) -m 2G -nic none $(VIRGL_GPU) -trace enable=virtio_gpu_cmd_set_scanout
endef

virtio-gpu-virgl-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu-virgl
	$(call VIRGL_RUN,$(BIOS_TEST_IMAGE))
	$(call VIRGL_MODESET_RUN,$(BIOS_TEST_IMAGE))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,virtio-gpu-virgl
	$(call VIRGL_RUN,$(UEFI_TEST_IMAGE))
	$(call VIRGL_MODESET_RUN,$(UEFI_TEST_IMAGE))

# Bad Apple itself, from the original video (ffmpeg; not part of the
# tests): initramfs/badapple/ (git-ignored), played by `badapple`.
BAD_APPLE_SRC ?= ../bad-apple-terminal/data
badapple-data:
	./scripts/make-badapple.py $(BAD_APPLE_SRC) initramfs/badapple

# A hybrid ISO (scripts/make-iso.sh) that boots under BIOS and UEFI, as a
# CD or written to a USB stick, with CMDLINE built in. Its tools (GRUB,
# xorriso, mtools, dosfstools) come with `nix develop`.
ISO_IMAGE := target/saeos.iso
iso: olddefconfig initramfs
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) $(FEATURE_ARGS)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) $(FEATURE_ARGS)
	CMDLINE='$(CMDLINE)' ./scripts/make-iso.sh target/$(BIOS_TARGET)/debug/$(KERNEL) target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(INITRAMFS_IMAGE) $(ISO_IMAGE)

# Publish PXE files separately from the long-running LAN server.
BOOT_TYPE ?= bios
NETBOOT_ROOT ?= target/saeos-netboot
NETBOOT_HTTP_PORT ?= 8090
NETBOOT_IPXE_ARCHIVE ?= target/downloads/ipxeboot-v2.0.0.tar.gz
NETBOOT_IPXE_EFI ?= ipxe-legacy.efi
ifneq ($(filter netboot netboot-serve netboot-test,$(MAKECMDGOALS)),)
ifneq ($(BOOT_TYPE),bios)
ifneq ($(BOOT_TYPE),uefi)
$(error BOOT_TYPE must be bios or uefi, got '$(BOOT_TYPE)')
endif
endif
endif
ifeq ($(BOOT_TYPE),uefi)
NETBOOT_TARGET := $(UEFI_TARGET)
NETBOOT_KERNEL_SUFFIX := .efi
NETBOOT_TEST_FEATURES := $(UEFI_TEST_FEATURES)
else
NETBOOT_TARGET := $(BIOS_TARGET)
NETBOOT_KERNEL_SUFFIX :=
NETBOOT_TEST_FEATURES := $(BIOS_TEST_FEATURES)
endif
NETBOOT_INITRAMFS_TARGET := $(if $(IS_DEV_ENABLED),$(DEV_INITRAMFS_TARGET),$(INITRAMFS_TARGET))
NETBOOT_INITRAMFS_IMAGE := $(if $(IS_DEV_ENABLED),$(DEV_INITRAMFS_IMAGE),$(INITRAMFS_IMAGE))
ifeq ($(IS_DEV_ENABLED),)
NETBOOT_KERNEL := target/$(NETBOOT_TARGET)/debug/$(KERNEL)$(NETBOOT_KERNEL_SUFFIX)
NETBOOT_KERNEL_BUILD = cargo build -p $(KERNEL) --target $(NETBOOT_TARGET) $(FEATURE_ARGS)
else
NETBOOT_KERNEL := target/$(NETBOOT_TARGET)/$(DEV_KERNEL_DIR)/$(KERNEL)$(NETBOOT_KERNEL_SUFFIX)
NETBOOT_KERNEL_BUILD = cargo build -p $(KERNEL) --profile $(DEV_KERNEL_PROFILE) --target $(NETBOOT_TARGET) $(FEATURE_ARGS) --features e1000,rtc,virtio-rng,virtio-blk
endif
ifeq ($(SWAY),y)
ifneq ($(filter netboot netboot-serve netboot-test,$(MAKECMDGOALS)),)
ifneq ($(BOOT_TYPE),uefi)
$(error SWAY=y requires BOOT_TYPE=uefi for netboot)
endif
endif
NETBOOT_BASE := $(NETBOOT_INITRAMFS_IMAGE)
NETBOOT_INITRAMFS_IMAGE := target/desktop/netboot-sway.cpio
NETBOOT_KERNEL_BUILD += --features framebuffer,keyboard,usb-keyboard,usb-mouse,rtc,virtio-gpu
.PHONY: netboot-desktop-image
netboot: netboot-desktop-image
netboot-desktop-image: $(NETBOOT_INITRAMFS_TARGET) sway-ports
	$(MKINITRAMFS) build $(C_SDK_SRC)/wayland/wayland-initramfs.toml $(if $(or $(IS_DEV_ENABLED),$(GNU_CORE_UTILS_ENABLED)),,--add-manifest $(C_SDK_SRC)/wayland/wayland-runtime-base.toml) -o $(DESKTOP_DIR)/graphics.cpio
	cat $(NETBOOT_BASE) $(DESKTOP_DIR)/graphics.cpio > $(DESKTOP_DIR)/netboot-base.cpio
	python3 $(DESKTOP_SRC)/image.py $(DESKTOP_DIR)/netboot-base.cpio $(NETBOOT_INITRAMFS_IMAGE) --sway --preserve-accounts
endif
netboot: private export CMDLINE := $(CMDLINE)
netboot: olddefconfig $(NETBOOT_INITRAMFS_TARGET)
	$(NETBOOT_KERNEL_BUILD)
	./scripts/make-netboot.sh $(NETBOOT_KERNEL) $(NETBOOT_INITRAMFS_IMAGE) "$(NETBOOT_ROOT)" "$(BOOT_TYPE)"

netboot-serve: netboot
	NETBOOT_IPXE_ARCHIVE="$(NETBOOT_IPXE_ARCHIVE)" NETBOOT_IPXE_EFI="$(NETBOOT_IPXE_EFI)" ./scripts/serve-netboot.sh "$(NETBOOT_ROOT)" "$(NETBOOT_IFACE)" "$(NETBOOT_NETWORK)" "$(NETBOOT_MAC)" "$(NETBOOT_HTTP_PORT)" "$(BOOT_TYPE)"

# Physical USB keyboard validation image, independent of the saved configuration.
usb-keyboard-iso: initramfs
	$(USB_KEYBOARD_BUILD) --target $(BIOS_TARGET) --features $(USB_KEYBOARD_FEATURES),vga-text
	$(USB_KEYBOARD_BUILD) --target $(UEFI_TARGET) --features $(USB_KEYBOARD_FEATURES),framebuffer
	CMDLINE='$(CMDLINE)' ./scripts/make-iso.sh $(USB_KEYBOARD_BIOS) $(USB_KEYBOARD_UEFI) $(INITRAMFS_IMAGE) target/saeos-usb-keyboard.iso

# The ISO booted four ways: BIOS and UEFI, each from a CD and a USB stick.
# Its initramfs holds only hello (scripts/iso-test-initramfs.toml), which
# runs as init only if the kernel got both the initramfs and the command
# line.
ISO_TEST_IMAGE := target/saeos-test.iso
ISO_TEST_RUN = QEMU_TEST_EXPECT='hello from userspace \(/bin/hello, pid 1\)' ./scripts/run-qemu-test.sh ./scripts/runner-iso.sh $(ISO_TEST_IMAGE) $(ACCEL_ARGS) -m 2G
iso-test: userspace
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	$(MKINITRAMFS) build scripts/iso-test-initramfs.toml -o target/initramfs-iso-test.cpio
	CMDLINE='init=/bin/hello' ./scripts/make-iso.sh target/$(BIOS_TARGET)/debug/$(KERNEL) target/$(UEFI_TARGET)/debug/$(KERNEL).efi target/initramfs-iso-test.cpio $(ISO_TEST_IMAGE)
	ISO_FIRMWARE=bios ISO_MEDIUM=cdrom $(ISO_TEST_RUN)
	ISO_FIRMWARE=bios ISO_MEDIUM=usb $(ISO_TEST_RUN)
	ISO_FIRMWARE=uefi ISO_MEDIUM=cdrom $(ISO_TEST_RUN)
	ISO_FIRMWARE=uefi ISO_MEDIUM=usb $(ISO_TEST_RUN)

ifeq ($(SWAY),y)
netboot-test: initramfs-sway-test gop-kernel netboot-desktop-image
	@set -eu; work=$$(mktemp -d "$(abspath target)/gop-netboot.XXXXXX"); \
	trap 'rm -rf -- "$$work"' EXIT; \
	export SWAY=y NETBOOT_IPXE_ARCHIVE="$(NETBOOT_IPXE_ARCHIVE)" NETBOOT_IPXE_EFI="$(NETBOOT_IPXE_EFI)"; \
	GOP_SUITE=published ./scripts/test-netboot.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(NETBOOT_INITRAMFS_IMAGE) "$$work" uefi $(ACCEL_ARGS); \
	GOP_SUITE=sessions ./scripts/test-netboot.sh target/$(UEFI_TARGET)/debug/$(KERNEL).efi $(DESKTOP_DIR)/sway.cpio "$$work" uefi $(ACCEL_ARGS)
else
netboot-test: userspace
	cargo build -p $(KERNEL) --target $(NETBOOT_TARGET) --features $(NETBOOT_TEST_FEATURES),user-test
	@set -eu; \
	work=$$(mktemp -d "$(abspath target)/saeos-netboot-test.XXXXXX"); \
	trap 'rm -rf -- "$$work"' EXIT; \
	$(MKINITRAMFS) build scripts/iso-test-initramfs.toml -o "$$work/initramfs.cpio"; \
	cp target/x86_64-saeos/release/hello "$$work/hello"; \
	printf '%s\n' '[[file]]' 'source = "hello"' 'target = "/bin/hello-next"' 'mode = 0o755' > "$$work/next.toml"; \
	$(MKINITRAMFS) build "$$work/next.toml" -o "$$work/next.cpio"; \
	NETBOOT_IPXE_ARCHIVE="$(NETBOOT_IPXE_ARCHIVE)" NETBOOT_IPXE_EFI="$(NETBOOT_IPXE_EFI)" ./scripts/test-netboot.sh $(NETBOOT_KERNEL) "$$work/initramfs.cpio" "$$work" "$(BOOT_TYPE)" $(ACCEL_ARGS)

endif

# The interactive shell as init, typed at: "echo typed-ok", "cd /etc",
# "pwd", "exit 5" (the exit status is the verdict).
SHELL_KEYS := e c h o spc t y p e d minus o k ret c d spc slash e t c ret p w d ret e x i t spc 5 ret

# Console input, typed once usertest is reading: "hello tty", Enter,
# "abx", Backspace, "c", Enter, Ctrl-D; on the PS/2 keyboard, then on the
# serial port (CR for Enter, DEL for Backspace, as a terminal sends).
TTY_INPUT := QEMU_TEST_INPUT_AFTER="usertest: tty ready"
TTY_KEYS := h e l l o spc t t y ret a b x backspace c ret ctrl-d
TTY_SERIAL := hello tty\rabx\x7fc\r\x04

# A task executes ud2: the #UD report must name it.
fault-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),fault-test
	QEMU_TEST_SYMBOLS="fault_tests::fault_test_task" QEMU_TEST_EXPECT="INVALID OPCODE \(#UD\).*task 'fault-test'" $(QEMU_TEST) $(BIOS_TEST_IMAGE) -m $(TEST_MEM)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),fault-test
	QEMU_TEST_SYMBOLS="fault_tests::fault_test_task" QEMU_TEST_EXPECT="INVALID OPCODE \(#UD\).*task 'fault-test'" $(QEMU_TEST) $(UEFI_TEST_IMAGE) -m $(TEST_MEM)

# A task panics while holding the console and serial locks: the report must
# still come out instead of deadlocking.
panic-lock-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),panic-lock-test
	QEMU_TEST_SYMBOLS="fault_tests::panic_lock_test_task" QEMU_TEST_EXPECT="panic-lock-test: deliberate panic" $(QEMU_TEST) $(BIOS_TEST_IMAGE) -m $(TEST_MEM)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),panic-lock-test
	QEMU_TEST_SYMBOLS="fault_tests::panic_lock_test_task" QEMU_TEST_EXPECT="panic-lock-test: deliberate panic" $(QEMU_TEST) $(UEFI_TEST_IMAGE) -m $(TEST_MEM)

mm-guard-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),mm-guard-test
	QEMU_TEST_SYMBOLS="guard_test_task::recurse" QEMU_TEST_EXPECT="KERNEL STACK OVERFLOW in task 'guard-test'" $(QEMU_TEST) $(BIOS_TEST_IMAGE) -m $(TEST_MEM)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),mm-guard-test
	QEMU_TEST_SYMBOLS="guard_test_task::recurse" QEMU_TEST_EXPECT="KERNEL STACK OVERFLOW in task 'guard-test'" $(QEMU_TEST) $(UEFI_TEST_IMAGE) -m $(TEST_MEM)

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

menuconfig:
	$(RATCONF) menuconfig

defconfig:
	$(RATCONF) defconfig

tinyconfig:
	$(RATCONF) tinyconfig

olddefconfig:
	$(RATCONF) olddefconfig

savedefconfig:
	$(RATCONF) savedefconfig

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

DEV_RUN_MEM = $(if $(filter file,$(origin RUN_MEM)),4G,$(RUN_MEM))
DEV_NET ?= -nic user,model=e1000
DEV_RNG ?= -object rng-random,id=devrng,filename=/dev/urandom -device virtio-rng-pci,rng=devrng,disable-legacy=on

run-dev: olddefconfig $(DEV_INITRAMFS_TARGET) $(DISK_DEP)
	cargo build -p $(KERNEL) --profile $(DEV_KERNEL_PROFILE) --target $(BIOS_TARGET) $(FEATURE_ARGS) --features e1000,rtc,virtio-rng,virtio-blk
	INITRAMFS=$(DEV_INITRAMFS_IMAGE) CMDLINE='$(CMDLINE)' ./scripts/runner-bios-x86_64.sh \
		target/$(BIOS_TARGET)/$(DEV_KERNEL_DIR)/$(KERNEL) -m $(DEV_RUN_MEM) $(ACCEL_ARGS) $(DEV_NET) $(DEV_RNG) $(DISK_ARGS) $(QEMU_ARGS)

run-dev-uefi: olddefconfig $(DEV_INITRAMFS_TARGET) $(DISK_DEP)
	cargo build -p $(KERNEL) --profile $(DEV_KERNEL_PROFILE) --target $(UEFI_TARGET) $(FEATURE_ARGS) --features e1000,rtc,virtio-rng,virtio-blk
	INITRAMFS=$(DEV_INITRAMFS_IMAGE) CMDLINE='$(CMDLINE)' ./scripts/runner-uefi-x86_64.sh \
		target/$(UEFI_TARGET)/$(DEV_KERNEL_DIR)/$(KERNEL).efi -m $(DEV_RUN_MEM) $(ACCEL_ARGS) $(DEV_NET) $(DEV_RNG) $(DISK_ARGS) $(QEMU_ARGS)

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

clean:
	cargo clean

distclean: clean
	rm -f .config .config.cargo.toml defconfig.toml

mrproper: distclean
	rm -rf result result-*

nix-gc:
	nix-collect-garbage -d

authors:
	@set -eu; \
	authors=$$(git log --no-merges --format='%aN' HEAD); \
	printf '%s\n' "$$authors" | LC_ALL=C sort -u > AUTHORS

help:
	@echo "SaeOS build targets:"
	@echo "  openssl-port initramfs-openssl run-openssl run-openssl-uefi openssl-test (opt-in)"
	@echo "  GNU_CORE_UTILS=y (opt-in on run, run-uefi, run-debug, run-uefi-debug, run-dev, run-dev-uefi, netboot, netboot-serve)"
	@echo "  coreutils-port initramfs-gnu initramfs-dev-gnu gnu-coreutils-test native-coreutils-test"
	@echo "  all bios uefi asm asm-bios asm-uefi run run-uefi run-debug run-uefi-debug check"
	@printf '%s\n' '  Launch the debug build in QEMU with SMP and a USB mouse' \
	    "    make run-debug QEMU_ARGS='-smp 4 -device qemu-xhci,id=xhci -device usb-mouse,bus=xhci.0,usb_version=1'"
	@echo "  dev-gpu (UEFI) and dev-gpu-bios start a root shell with 2D, VirGL, and console displays"
	@echo "    Run modetest --list-gpus to inspect GPU outputs or fbtest --device /dev/fb1 to draw. Override GPU_DISPLAY to select the host frontend."
	@printf '%s\n' '  UEFI example with SMP, VirtIO graphics, DHCP networking, and AC97 audio' \
	    '    make run-uefi-debug RUN_MEM=2G CMDLINE="loglevel=info" \' \
	    '      QEMU_ARGS="-smp 4 -cpu host -nic user,model=e1000 -display gtk \' \
	    '        $(VIRTIO_GPU)" \' \
	    '      SOUND=pipewire SOUND_CARD=ac97' \
	    '    Enable Drivers -> VirtIO GPU 2D in make menuconfig (use KVM=false and -cpu max without /dev/kvm).' \
	    '    fbtest and badapple draw to /dev/fb0 (the VirtIO scanout: switch to it from the QEMU View menu,' \
	    '    or pass CMDLINE="saeos.fb=boot" to draw on the main VGA/GOP window). Run make badapple-data first for badapple.'
	@printf '%s\n' '  IOMMU + SMP example (Intel VT-d with x2APIC Interrupt Remapping on Q35)' \
	    '    make run-debug RUN_MEM=2G QEMU_ARGS="-smp 4 -cpu max -machine q35,kernel-irqchip=split -device intel-iommu,intremap=on,eim=on"'
	@echo "  userspace initramfs initramfs-test (from initramfs.toml)"
	@echo "  c-sdk c-sdk-test headers_check nasm-port-test make-port-test"
	@echo "  bash-port native-bash-test coreutils-source native-coreutils-test"
	@echo "  initramfs-dev run-dev (developer image with the C SDK installed in /usr)"
	@echo "  process-bench (PROCESS_BENCH_MODE=quick reduces counts and skips Bash configure, DEV_KERNEL_PROFILE=dev for debug)"
	@echo "  badapple-data (convert Bad Apple video into initramfs/badapple/ for /bin/badapple)"
	@echo "  prep-sshd sets the SaeOS development password; run-sshd starts QEMU with host SSH"
	@echo "  iso: target/saeos.iso for BIOS and UEFI, CD or USB stick (CMDLINE built in)"
	@echo "  netboot netboot-serve netboot-test (PXE with BOOT_TYPE=bios|uefi, optional IS_DEV=y, GNU_CORE_UTILS=y and UEFI SWAY=y)"
	@echo "  menuconfig defconfig tinyconfig olddefconfig savedefconfig"
	@echo "  test boot-test iommu-test smp-test smp-stress user-test net-test net-peer-test tcp-test ssh-test rng-test usb-keyboard-test sound-test fb-test virtio-gpu-test badapple-test iso-test usb-keyboard-iso host-test miri mm-stress mm-stress-uefi mm-guard-test fault-test panic-lock-test"
	@echo "  fb-multi-test modeset-test gpu-modeset-test virtio-gpu-virgl-test (the VirGL test needs a QEMU OpenGL display backend)"
	@echo "  compositor-test gpu-topology-test (the topology test needs a QEMU D-Bus display backend)"
	@echo "  kani-mapping kani-buddy (bounded Kani checks of production MM code)"
	@echo "  verify (Kani + Lean + Verus, 8 GiB cap; override with VERIFY_MEMORY_MAX)"
	@echo "  fmt-check clippy"
	@echo "  authors (regenerate AUTHORS from Git history)"
	@echo "  debug debug-uefi gdb gdb-uefi symbolize LOG=<file>"
	@echo "  clean distclean mrproper nix-gc"

.PHONY: compositor-test
define COMPOSITOR_RUN
	CMDLINE='saeos.test.seat-overflow init=/test/bin/usertest -- compositor' QEMU_TEST_EXPECT="$$(printf '%s\n' 'seat: activation survives input overflow' 'usertest: compositor PASS')" \
	QEMU_TEST_KEY_STEPS="$$(printf '%s\n' 'compositor: tty1 clients|ctrl-alt-f2' 'compositor: tty2 frame|x' 'compositor: tty2 key|ctrl-alt-f1')" \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' 'compositor: tty1 clients|$(abspath $(2))-clients.ppm|saeos-gpu-a' 'compositor: tty2 frame|$(abspath $(2))-tty2.ppm|saeos-gpu-a' 'compositor: tty1 resumed|$(abspath $(2))-resumed.ppm|saeos-gpu-a' 'compositor: tty1 console restored|$(abspath $(2))-text.ppm')" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py split $(2)-clients.ppm 1024x768 ff0000 00ff00 && \
		./scripts/check-screen.py solid $(2)-tty2.ppm 1024x768 0000ff && \
		./scripts/check-screen.py split $(2)-resumed.ppm 1024x768 000000 00ff00 0000ff && \
		./scripts/check-screen.py console $(2)-text.ppm" \
	$(USER_TEST_RUN) $(1) -m 2G -vga std -nic none $(MULTI_GPU_A_DEVICE) $(3)
endef

compositor-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	$(call COMPOSITOR_RUN,$(BIOS_TEST_IMAGE),target/compositor-bios)
	CMDLINE='init=/test/bin/usertest -- local-backlog' QEMU_TEST_EXPECT='usertest: local backlog PASS' $(USER_TEST_RUN) $(BIOS_TEST_IMAGE) -m 2G -vga std -nic none
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(subst $(COMMA)keyboard,,$(UEFI_TEST_FEATURES)),usb-keyboard,user-test,virtio-gpu
	$(call COMPOSITOR_RUN,$(UEFI_TEST_IMAGE),target/compositor-uefi,-device qemu-xhci$(COMMA)id=xhci -device usb-kbd$(COMMA)bus=xhci.0$(COMMA)usb_version=1)

.PHONY: gpu-topology-test
gpu-topology-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	CMDLINE='$(MULTI_FB_TEST) -- gpu-topology' QEMU_TEST_EXPECT='usertest: gpu topology PASS' \
	QEMU_TEST_DISPLAY=dbus QEMU_TEST_DBUS_RESIZE="$$(printf '%s\n' 'usertest: gpu topology waiting for connection|2 800 600' 'usertest: gpu topology waiting for resize|1 1152 864')" \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' 'usertest: gpu topology resized|$(abspath target/topology-resized.ppm)|saeos-gpu-a|0' 'usertest: gpu topology resized|$(abspath target/topology-connected.ppm)|saeos-gpu-a|1')" \
	QEMU_TEST_POSTCHECK='./scripts/check-screen.py solid target/topology-resized.ppm 1152x864 663399 && ./scripts/check-screen.py solid target/topology-connected.ppm 1024x768 408080' \
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) dbus-run-session -- ./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 2G -vga std -nic none $(MULTI_GPU_A_DEVICE),max_outputs=2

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

# Split-console desktop images are opt-in. The serial console remains available
# to the test driver while tty1 and tty2 run independent foreground jobs.
DESKTOP_SRC := $(C_SDK_SRC)/desktop
DESKTOP_DIR := target/desktop
DESKTOP_QEMU := $(DEV_RNG) -smp 2 -vga std -nic none $(MULTI_GPU_A_DEVICE)
DESKTOP_FEATURES := rtc,virtio-gpu,gpm

.PHONY: desktop-probe desktop-kernels initramfs-rootless wayland-rootless-test
desktop-kernels:
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),$(DESKTOP_FEATURES)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),$(DESKTOP_FEATURES)

desktop-probe: dynamic-sdk
	mkdir -p $(DESKTOP_DIR)
	$(C_SDK)/saeos-cc -Wall -Werror $(DESKTOP_SRC)/probe.c -o $(DESKTOP_DIR)/probe

initramfs-rootless: initramfs-wayland desktop-probe
	python3 $(DESKTOP_SRC)/image.py $(C_PORTS)/initramfs-wayland.cpio $(DESKTOP_DIR)/rootless.cpio --no-groups

DESKTOP_LLVM = SAEOS_CLANG=$(SAEOS_CLANG) SAEOS_AR=$(SAEOS_AR) bash $(C_SDK_SRC)/llvm/build.sh $(C_SDK) $(C_PORTS)/distfiles $(DESKTOP_DIR)/llvm

.PHONY: sway-fetch sway-ports initramfs-sway initramfs-sway-test dev-sway
sway-fetch: wayland-fetch
	bash $(DESKTOP_SRC)/fetch.sh $(DESKTOP_DIR)
	$(DESKTOP_LLVM) fetch

sway-ports: sway-fetch wayland-ports
	$(DESKTOP_LLVM) desktop
	SAEOS_CLANG=$(SAEOS_CLANG) bash $(DESKTOP_SRC)/build.sh $(C_SDK) $(C_PORTS) $(DESKTOP_DIR)

initramfs-sway: initramfs-wayland sway-ports
	python3 $(DESKTOP_SRC)/image.py $(C_PORTS)/initramfs-wayland.cpio $(DESKTOP_DIR)/initramfs-sway.cpio --sway

initramfs-sway-test: initramfs-wayland sway-ports desktop-probe
	python3 $(DESKTOP_SRC)/image.py $(C_PORTS)/initramfs-wayland.cpio $(DESKTOP_DIR)/sway.cpio --sway --no-groups

dev-sway: olddefconfig initramfs-sway desktop-kernels
	INITRAMFS=$(DESKTOP_DIR)/initramfs-sway.cpio CMDLINE='' $(UEFI_TEST_IMAGE) -m 2G -display gtk $(DESKTOP_QEMU) $(QEMU_ARGS)

define run-desktop-suite
	python3 scripts/desktop-test.py $(DESKTOP_DIR)/$(1).cpio bios $(2) $(BIOS_TEST_IMAGE) $(DESKTOP_QEMU)
	python3 scripts/desktop-test.py $(DESKTOP_DIR)/$(1).cpio uefi $(2) $(UEFI_TEST_IMAGE) $(DESKTOP_QEMU)
endef

.PHONY: sway-test foot-test sway-session-test desktop-test
wayland-rootless-test: initramfs-rootless desktop-kernels
	$(call run-desktop-suite,rootless,tinywl)

sway-test foot-test sway-session-test: initramfs-sway-test desktop-kernels
	$(call run-desktop-suite,sway,$(if $(filter sway-session-test,$@),sessions,$(@:-test=)))

.PHONY: sway-login-test
sway-login-test: initramfs-sway desktop-kernels
	$(call run-desktop-suite,initramfs-sway,login)

.NOTPARALLEL: desktop-test
desktop-test: wayland-rootless-test sway-test foot-test sway-session-test sway-login-test

.PHONY: sway-bench
sway-bench: initramfs-sway-test desktop-kernels
	python3 scripts/desktop-test.py $(DESKTOP_DIR)/sway.cpio bench-1024 bench $(BIOS_TEST_IMAGE) $(DESKTOP_QEMU)
	python3 scripts/desktop-test.py $(DESKTOP_DIR)/sway.cpio bench-1920 bench $(BIOS_TEST_IMAGE) $(subst xres=1024,xres=1920,$(subst yres=768,yres=1080,$(DESKTOP_QEMU)))

GOP_QEMU := $(DEV_RNG) -smp 2 -vga std -nic none
.PHONY: gop-kernel dev-sway-gop sway-gop-test sway-gop-session-test sway-gop-bench desktop-gop-test
gop-kernel:
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),$(DESKTOP_FEATURES)

dev-sway-gop: initramfs-sway gop-kernel
	INITRAMFS=$(DESKTOP_DIR)/initramfs-sway.cpio CMDLINE='' $(UEFI_TEST_IMAGE) -m 2G -display gtk $(GOP_QEMU) $(QEMU_ARGS)

sway-gop-test sway-gop-session-test sway-gop-bench: initramfs-sway-test gop-kernel
	python3 scripts/desktop-test.py $(DESKTOP_DIR)/sway.cpio gop $(if $(filter sway-gop-bench,$@),bench,$(if $(filter sway-gop-test,$@),sway,sessions)) $(UEFI_TEST_IMAGE) $(GOP_QEMU)
	$(if $(filter sway-gop-test,$@),python3 scripts/desktop-test.py $(DESKTOP_DIR)/sway.cpio gop foot $(UEFI_TEST_IMAGE) $(GOP_QEMU))

.PHONY: gop-display-test
gop-display-test:
	mkdir -p $(DESKTOP_DIR)
	rustc --edition 2024 --test kernel/src/drivers/fb/gop_pixels.rs -o $(DESKTOP_DIR)/gop-display-test
	$(DESKTOP_DIR)/gop-display-test

desktop-gop-test: gop-display-test sway-gop-test sway-gop-session-test
	$(MAKE) netboot-test BOOT_TYPE=uefi SWAY=y
