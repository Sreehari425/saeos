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
