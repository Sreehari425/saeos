# Project status

## Current status

The project can boot as a 64-bit kernel through both legacy BIOS and UEFI and
run inside QEMU. The current codebase includes:

- Rust `no_std` kernel code
- BIOS boot support and UEFI boot support
- GDT, TSS, IDT, and interrupt handling
- Legacy 8259 PIC and APIC/IOAPIC support
- Higher-half kernel (top 2 GiB) on both boot paths; the lower half is left
  empty for user address spaces
- Buddy physical frame allocator with per-frame reference counts, and paging
- A kernel heap (small-object classes plus a page-backed heap)
- Guarded kernel stacks with stack-overflow detection
- [Demand-paged RAMFS executables and user stacks](native-builds.md#how-executable-loading-works),
  with immutable file snapshots and a bounded cache of shared executable pages
- Preemptive multi-CPU EEVDF kernel task scheduler with SMP support up to 64
  CPUs (BIOS + UEFI, xAPIC & x2APIC, per-CPU `GS`/GDT/TSS/IST, synchronous
  cross-CPU TLB shootdowns, reschedule IPIs, `saeos.smp=` / `saeos.smp.maxcpus=`,
  and `/proc/cpuinfo`)
- A VFS with ramfs (`/`), devfs (`/dev`), procfs (`/proc`), and
  per-process file descriptors
- A cpio initramfs loaded by the bootloader, and a Linux-style kernel
  command line (`/proc/cmdline`)
- Userspace in ring 3: boots to `/sbin/init` and an interactive `/bin/sh`
  with `ls`, `cat`, `echo`, `mkdir`, `rm`, `mv`, `stat`; Linux-numbered
  syscalls (`fork` with copy-on-write, `clone`, `futex`, `execve`, `wait4`,
  `mmap`, `tgkill`, ...), preemptive multi-core userspace threads with
  per-thread TLS, per-thread signal masks, and futex-backed synchronization
  (`libsaeos::thread`, `libsaeos::sync`), console line editing, and libsaeos,
  a C library in Rust
- Multi-segment PCI enumeration (ACPI `MCFG` ECAM + port fallback, buses behind
  bridges, BARs, capabilities) with a driver-matching layer; `lspci` and `/proc/pci`
- DMA buffers (contiguous, scatter-gather, zero-copy streaming) and MSI / MSI-X
  multi-vector interrupts for drivers
- Hardware IOMMU for Intel VT-d (`DMAR`) and AMD-Vi (`IVRS`) with lock-free
  runtime topology, per-domain & leaf per-unit locking, per-device IOVA
  isolation, Queued Invalidation, Interrupt Remapping (xAPIC and x2APIC for
  PCI MSI/MSI-X, IOAPIC, and MSI-capable HPETs with source-ID validation and
  live SMP IRQ affinity retargeting), PCIe ATS (Device-TLB) support &
  invalidation, 2 MiB and 1 GiB huge I/O pages, scatter-gather DMA & framebuffer
  `mmap`, fault reporting, VFIO-lite userspace PCI passthrough (`/dev/vfio`,
  explicit-IOVA `GPA -> HPA` domains, whole-group dynamic rebinding, PCIe FLR,
  CoW-safe `pin_user_pages`, uncacheable BAR `mmap`, remapped MSI delivery, and
  DMA fault quarantine), `saeos.iommu=` / `saeos.iommu.intremap=` /
  `saeos.iommu.ats=` / `saeos.x2apic=` policy control, `/proc/iommu`, and
  per-CPU `/proc/interrupts`
- QEMU E1000 Ethernet, DHCPv4, UDP sockets, DNS lookup, and userspace `ping`
- Sound: Intel HD Audio and AC'97 drivers behind `/dev/dsp` (the OSS
  interface), with sample-rate conversion, and `play` for WAV files
- `/dev/fb0` for programs, and `badapple`, which plays Bad Apple!! in
  black and white, in step with its sound
- Clocks and sleeping for programs (`clock_gettime`, `nanosleep`, `sleep`)
- VGA text and UEFI GOP framebuffer consoles
- Serial output, keyboard input, and basic shell commands
- PIT, RTC, TSC, and local APIC timer support
- Compile-time configuration through `ratconf`

## Roadmap

The roadmap is intentionally ambitious. The order may change as the kernel
grows.

- [x] Boot
- [x] GDT / IDT
- [x] Interrupt controllers
- [x] Physical memory management
- [x] Paging
- [x] Heap
- [x] Basic drivers
- [x] Timer
- [x] Tasks
- [x] Scheduler
- [x] Context switching
- [ ] User mode
- [ ] Syscalls
- [ ] Processes
- [ ] Filesystem
- [x] IPv4 networking on QEMU E1000
- [ ] TCP and additional network devices
- [ ] Better hardware support
- [ ] Rewrite the build system for fun
- [ ] ...whatever madness comes next
