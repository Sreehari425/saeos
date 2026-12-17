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
