//! Ring 3 userspace PCI driver test over `/dev/vfio` (`usertest -- vfio`).
//!
//! Drives QEMU's `edu` PCI device (`1234:11e8`) completely from Ring 3:
//! 1. Verifies `/dev/vfio` info, exclusive whole-group binding, and rejection
//!    of kernel-driver-owned devices (e.g. `AC97` `8086:2415`).
//! 2. Maps BAR 0 uncacheable (`PCD=1`) and checks `edu` ID + liveness register.
//! 3. Maps a 2-page Ring 3 buffer at an explicit >4 GiB IOVA (`0x2_0000_0000`),
//!    enables remapped MSI IRQ delivery via `poll` + `read`, and verifies full
//!    round-trip `RAM -> edu -> RAM` DMA integrity.
//! 4. Tests CoW + pinning safety (`fork()` after `dma_map`, and `munmap()`
//!    before `dma_unmap()`).
//! 5. Triggers an intentional hardware DMA fault to an unmapped IOVA
//!    (`0xdead_beef_0000`), verifies `POLLERR` + quarantine + `EIO` on new
//!    `dma_map`, and verifies `VFIO_RESET_DEVICE` recovery + clean DMA after.
//! 6. Forks a child that binds `edu`, maps BAR 0, pins 16 pages, enables MSI,
//!    and gets `SIGKILL`ed mid-session; parent verifies clean teardown, 0
//!    stray `vfio_domains` in `/proc/iommu`, and immediate rebind + DMA!

use alloc::string::String;
use libsaeos::descriptor::{POLLERR, POLLIN};
use libsaeos::errno::Errno;
use libsaeos::fs;
use libsaeos::process;
use libsaeos::raw;
use libsaeos::thread;
use libsaeos::time;
use libsaeos::vfio::{VfioDevice, abi};
use libsaeos::{
    PROT_EXEC, PROT_NONE, PROT_READ, PROT_WRITE, exit, exited_with, fork, killed_by,
    mmap_anonymous, munmap, println, wait4, write,
};

const PAGE: usize = 4096;

// QEMU `edu` (`1234:11e8`) BAR 0 register offsets.
const EDU_ID: usize = 0x00;
const EDU_LIVENESS: usize = 0x04;
const EDU_IRQ_STATUS: usize = 0x24;
const EDU_IRQ_ACK: usize = 0x64;
const EDU_DMA_SRC: usize = 0x80;
const EDU_DMA_DST: usize = 0x88;
const EDU_DMA_COUNT: usize = 0x90;
const EDU_DMA_CMD: usize = 0x98;

const EDU_DEV_BUF: u64 = 0x40000;
const EDU_DMA_START: u32 = 0x01;
const EDU_DMA_TO_RAM: u32 = 0x02;
const EDU_DMA_IRQ: u32 = 0x04;

#[derive(Clone, Copy)]
struct PciAddr {
    seg: u16,
    bus: u8,
    dev: u8,
    func: u8,
}

fn say(text: &[u8]) {
    write(1, text);
}

fn fail(code: i32, what: &[u8]) -> ! {
    say(b"usertest: vfio FAIL: ");
    say(what);
    say(b"\n");
    exit(code)
}

fn parse_hex_u16(s: &str) -> Option<u16> {
    u16::from_str_radix(s, 16).ok()
}

fn parse_hex_u8(s: &str) -> Option<u8> {
    u8::from_str_radix(s, 16).ok()
}

fn parse_pci_addr(tok: &str) -> Option<PciAddr> {
    let (head, func_str) = tok.split_once('.')?;
    let func = parse_hex_u8(func_str)?;
    let mut parts = head.split(':');
    let first = parts.next()?;
    let second = parts.next()?;
    if let Some(third) = parts.next() {
        Some(PciAddr {
            seg: parse_hex_u16(first)?,
            bus: parse_hex_u8(second)?,
            dev: parse_hex_u8(third)?,
            func,
        })
    } else {
        Some(PciAddr {
            seg: 0,
            bus: parse_hex_u8(first)?,
            dev: parse_hex_u8(second)?,
            func,
        })
    }
}

fn find_pci_in_proc(vendor_device: &str) -> Option<PciAddr> {
    let text = fs::read_to_string("/proc/pci").ok()?;
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let Some(addr_tok) = words.next() else {
            continue;
        };
        let Some(id_tok) = words.next() else {
            continue;
        };
        if id_tok == vendor_device
            && let Some(addr) = parse_pci_addr(addr_tok)
        {
            return Some(addr);
        }
    }
    None
}

fn edu_wait_dma_idle(bar0: &libsaeos::vfio::MappedBar) {
    let deadline = time::now().saturating_add(2 * time::NANOS_PER_SECOND);
    while (bar0.read32(EDU_DMA_CMD) & EDU_DMA_START) != 0 {
        if time::now() >= deadline {
            fail(220, b"edu DMA timed out");
        }
        libsaeos::thread::yield_now();
    }
}

fn edu_roundtrip_dma(
    vfio: &VfioDevice,
    bar0: &libsaeos::vfio::MappedBar,
    iova_src: u64,
    iova_dst: u64,
    len: usize,
    use_irq: bool,
) {
    // 1. Host RAM -> edu internal buffer (0x40000).
    let flags = EDU_DMA_START | if use_irq { EDU_DMA_IRQ } else { 0 };
    bar0.write64(EDU_DMA_SRC, iova_src);
    bar0.write64(EDU_DMA_DST, EDU_DEV_BUF);
    bar0.write64(EDU_DMA_COUNT, len as u64);
    bar0.write32(EDU_DMA_CMD, flags);
    if use_irq {
        let revents = vfio
            .poll_events(2000)
            .unwrap_or_else(|_| fail(221, b"poll IRQ step 1"));
        if revents & POLLIN == 0 {
            fail(222, b"poll did not report POLLIN for DMA IRQ 1");
        }
        let count = vfio
            .read_irq_count()
            .unwrap_or_else(|_| fail(223, b"read IRQ count 1"));
        if count == 0 {
            fail(224, b"IRQ count was 0");
        }
        let status = bar0.read32(EDU_IRQ_STATUS);
        bar0.write32(EDU_IRQ_ACK, status);
    }
    edu_wait_dma_idle(bar0);

    // 2. edu internal buffer -> Host RAM destination.
    let flags2 = EDU_DMA_START | EDU_DMA_TO_RAM | if use_irq { EDU_DMA_IRQ } else { 0 };
    bar0.write64(EDU_DMA_SRC, EDU_DEV_BUF);
    bar0.write64(EDU_DMA_DST, iova_dst);
    bar0.write64(EDU_DMA_COUNT, len as u64);
    bar0.write32(EDU_DMA_CMD, flags2);
    if use_irq {
        let revents = vfio
            .poll_events(2000)
            .unwrap_or_else(|_| fail(225, b"poll IRQ step 2"));
        if revents & POLLIN == 0 {
            fail(226, b"poll did not report POLLIN for DMA IRQ 2");
        }
        let count = vfio
            .read_irq_count()
            .unwrap_or_else(|_| fail(227, b"read IRQ count 2"));
        if count == 0 {
            fail(228, b"IRQ count 2 was 0");
        }
        let status = bar0.read32(EDU_IRQ_STATUS);
        bar0.write32(EDU_IRQ_ACK, status);
    }
    edu_wait_dma_idle(bar0);
}

fn test_negative_bind_rejected(no_ir: bool) -> i32 {
    if no_ir {
        say(b"usertest: vfio no-ir check starting\n");
    } else {
        say(b"usertest: vfio no-iommu check starting\n");
    }
    let edu = find_pci_in_proc("1234:11e8").unwrap_or_else(|| fail(210, b"edu not in /proc/pci"));
    let vfio = VfioDevice::open().unwrap_or_else(|_| fail(211, b"open /dev/vfio"));
    let info = vfio.info().unwrap_or_else(|_| fail(212, b"vfio info"));
    if no_ir {
        if (info.flags & abi::INFO_FLAG_IR) != 0 {
            fail(213, b"expected INFO_FLAG_IR cleared when intremap=off");
        }
    } else if info.backend != abi::BACKEND_NONE {
        fail(213, b"expected BACKEND_NONE when iommu=off");
    }
    if vfio.bind_pci(edu.seg, edu.bus, edu.dev, edu.func) != Err(Errno::ENODEV) {
        fail(214, b"bind_pci did not return ENODEV");
    }
    if no_ir {
        say(b"usertest: vfio no-ir PASS\n");
    } else {
        say(b"usertest: vfio no-iommu PASS\n");
    }
    0
}

pub fn run(mode: Option<&[u8]>) -> i32 {
    if mode == Some(b"no-iommu") {
        return test_negative_bind_rejected(false);
    }
    if mode == Some(b"no-ir") {
        return test_negative_bind_rejected(true);
    }

    say(b"usertest: vfio starting\n");
    let edu = find_pci_in_proc("1234:11e8").unwrap_or_else(|| fail(210, b"edu not in /proc/pci"));

    // 1. Open /dev/vfio and verify strict IOMMU hardware backend.
    let vfio = VfioDevice::open().unwrap_or_else(|_| fail(211, b"open /dev/vfio"));
    let info = vfio.info().unwrap_or_else(|_| fail(212, b"vfio info"));
    if info.backend != abi::BACKEND_INTEL_VTD && info.backend != abi::BACKEND_AMD_VI {
        fail(213, b"no strict hardware IOMMU backend active");
    }
    if info.aw_bits < 39 {
        fail(214, b"unexpected IOMMU address width");
    }

    // 2. Reject non-root open, kernel-owned devices, system bridges, and AMD-Vi
    //    IOMMU's own PCI device.
    {
        let nonroot = fork();
        if nonroot < 0 {
            fail(214, b"fork nonroot check");
        }
        if nonroot == 0 {
            let _ = process::set_uid(1000);
            exit(if VfioDevice::open().err() == Some(Errno::EACCES) {
                0
            } else {
                1
            });
        }
        let mut st = 0i32;
        if wait4(nonroot, &mut st, 0) != nonroot || exited_with(st) != Some(0) {
            fail(214, b"non-root /dev/vfio open was not rejected with EACCES");
        }
    }
    if libsaeos::errno::check(write(vfio.fd(), b"bad")) != Err(Errno::EINVAL) {
        fail(214, b"write(/dev/vfio) did not return EINVAL");
    }
    if let Some(ac97) = find_pci_in_proc("8086:2415") {
        let probe = VfioDevice::open().unwrap_or_else(|_| fail(215, b"open second vfio"));
        if probe.bind_pci(ac97.seg, ac97.bus, ac97.dev, ac97.func) != Err(Errno::EBUSY) {
            fail(216, b"kernel-owned AC97 was not rejected with EBUSY");
        }
    }
    // Host bridge (00:00.0), ISA bridge (00:1f.0), and AMD-Vi IOMMU (1022:1419)
    // must never be bindable or resettable via VFIO!
    for &(seg, bus, dev, func) in &[(0u16, 0u8, 0u8, 0u8), (0, 0, 0x1f, 0)] {
        let probe = VfioDevice::open().unwrap_or_else(|_| fail(215, b"open sys probe"));
        if probe.bind_pci(seg, bus, dev, func).is_ok() {
            fail(216, b"system bridge device was allowed to bind via VFIO");
        }
    }
    if let Some(amdvi_dev) = find_pci_in_proc("1022:1419") {
        let probe = VfioDevice::open().unwrap_or_else(|_| fail(215, b"open amdvi probe"));
        if probe
            .bind_pci(amdvi_dev.seg, amdvi_dev.bus, amdvi_dev.dev, amdvi_dev.func)
            .is_ok()
        {
            fail(216, b"AMD-Vi IOMMU PCI device was allowed to bind via VFIO");
        }
    }
    if !fs::read_to_string("/proc/iommu")
        .unwrap_or_default()
        .contains("vfio_domains: 0")
    {
        fail(216, b"rejected binds leaked a vfio_domain");
    }

    // 3. Bind edu and verify a second /dev/vfio fd gets EBUSY on the same group.
    let bind = vfio
        .bind_pci(edu.seg, edu.bus, edu.dev, edu.func)
        .unwrap_or_else(|_| fail(217, b"bind edu failed"));
    if !bind.has_msi || bind.bars[0].kind != abi::BAR_KIND_MEM || bind.bars[0].size < 4096 {
        fail(218, b"unexpected edu bind metadata");
    }
    {
        let dup = VfioDevice::open().unwrap_or_else(|_| fail(219, b"open dup vfio"));
        if dup.bind_pci(edu.seg, edu.bus, edu.dev, edu.func) != Err(Errno::EBUSY) {
            fail(220, b"second vfio bind on edu did not return EBUSY");
        }
    }

    // 4. Map BAR 0 (Strong UC MMIO) and verify edu ID + liveness check, plus
    //    reject invalid BAR index, OOB length, PROT_EXEC, and dma_map of BAR VMA.
    if vfio.map_bar(6, PAGE as u64).is_ok()
        || vfio.map_bar(0, bind.bars[0].size + PAGE as u64).is_ok()
    {
        fail(228, b"invalid BAR mmap bounds were not rejected");
    }
    let bad_exec = raw::mmap_file(
        PAGE as u64,
        PROT_READ | PROT_WRITE | PROT_EXEC,
        raw::MAP_SHARED,
        vfio.fd(),
        0,
    );
    if bad_exec >= 0 {
        let _ = munmap(bad_exec as u64, PAGE as u64);
        fail(228, b"PROT_EXEC BAR mmap was not rejected");
    }
    let bar0 = vfio
        .map_bar(0, bind.bars[0].size)
        .unwrap_or_else(|_| fail(229, b"map BAR 0"));
    if vfio.dma_map(
        0x1_0000_0000,
        bar0.as_ptr() as u64,
        PAGE as u64,
        abi::DMA_READ | abi::DMA_WRITE,
    ) != Err(Errno::EINVAL)
    {
        fail(229, b"dma_map of BAR VMA was not rejected with EINVAL");
    }
    let id = bar0.read32(EDU_ID);
    if (id & 0xff) != 0xed {
        fail(230, b"edu ID register mismatch");
    }
    let test_pat = 0x5ae0_1234u32;
    bar0.write32(EDU_LIVENESS, test_pat);
    if bar0.read32(EDU_LIVENESS) != !test_pat {
        fail(231, b"edu liveness register mismatch");
    }

    // 5. Explicit >4 GiB IOVA DMA + remapped MSI IRQ round-trip.
    let buf_addr = mmap_anonymous(0, (2 * PAGE) as u64, PROT_READ | PROT_WRITE, 0);
    if buf_addr <= 0 {
        fail(232, b"mmap DMA buffer");
    }
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_addr as usize as *mut u8, 2 * PAGE) };
    buf[..PAGE].fill(0xaa);
    buf[PAGE..2 * PAGE].fill(0xbb);

    // Reject read-only buffer with DMA_WRITE and PROT_NONE with DMA_READ.
    let ro_addr = mmap_anonymous(0, PAGE as u64, PROT_READ, 0);
    if ro_addr <= 0 {
        fail(233, b"mmap RO page");
    }
    if vfio.dma_map(
        0x1_0000_0000,
        ro_addr as u64,
        PAGE as u64,
        abi::DMA_READ | abi::DMA_WRITE,
    ) != Err(Errno::EACCES)
    {
        fail(234, b"DMA_WRITE on PROT_READ page was not rejected");
    }
    let _ = munmap(ro_addr as u64, PAGE as u64);

    let none_addr = mmap_anonymous(0, PAGE as u64, PROT_NONE, 0);
    if none_addr <= 0 {
        fail(233, b"mmap PROT_NONE page");
    }
    if vfio.dma_map(0x1_0000_0000, none_addr as u64, PAGE as u64, abi::DMA_READ)
        != Err(Errno::EACCES)
    {
        fail(234, b"DMA_READ on PROT_NONE page was not rejected");
    }
    let _ = munmap(none_addr as u64, PAGE as u64);

    // Reject MSI aperture IOVA.
    if vfio.dma_map(
        0xfee0_0000,
        buf_addr as u64,
        PAGE as u64,
        abi::DMA_READ | abi::DMA_WRITE,
    ) != Err(Errno::EEXIST)
    {
        fail(235, b"MSI aperture IOVA was not rejected");
    }

    // Map 2 pages at explicit 64-bit IOVA 0x2_0000_0000.
    const EXPLICIT_IOVA: u64 = 0x2_0000_0000;
    vfio.dma_map(
        EXPLICIT_IOVA,
        buf_addr as u64,
        (2 * PAGE) as u64,
        abi::DMA_READ | abi::DMA_WRITE,
    )
    .unwrap_or_else(|_| fail(236, b"dma_map explicit IOVA"));

    let irq = vfio
        .enable_irq(0)
        .unwrap_or_else(|_| fail(237, b"enable_irq"));
    println!(
        "usertest: vfio bound edu group={} domain={} vector={} remapped={}",
        bind.group_id, bind.domain_id, irq.vector, irq.remapped
    );

    // 6. Real CoW + mprotect DMA isolation & coherence test (reproduces C2):
    //    - Page 0 = 0xAA, Page 1 = 0xBB before fork().
    //    - Parent DMAs page 0 -> page 1 (writing 0xAA via IOMMU into page 1).
    //    - Child MUST still read 0xBB on page 1 (eager copy on fork_cow).
    //    - Parent CPU-writes 0xCC to page 0, DMAs page 0 -> page 1, MUST see
    //      0xCC on page 1 (parent PTE stayed writable on the pinned frame!).
    let child_pid = fork();
    if child_pid < 0 {
        fail(239, b"fork for CoW pin check");
    }
    if child_pid == 0 {
        time::sleep(25 * time::NANOS_PER_MILLISECOND);
        let ok = buf[0] == 0xaa && buf[PAGE] == 0xbb && buf[2 * PAGE - 1] == 0xbb;
        exit(if ok { 0 } else { 1 });
    }
    edu_roundtrip_dma(
        &vfio,
        &bar0,
        EXPLICIT_IOVA,
        EXPLICIT_IOVA + PAGE as u64,
        PAGE,
        true,
    );
    if buf[PAGE] != 0xaa || buf[2 * PAGE - 1] != 0xaa {
        fail(238, b"DMA round-trip data mismatch");
    }
    let mut cstatus = 0i32;
    if wait4(child_pid, &mut cstatus, 0) != child_pid || exited_with(cstatus) != Some(0) {
        fail(240, b"CoW child saw DMA corruption on pinned page");
    }
    // Parent CPU-write after fork() must still land in the live pinned frame!
    buf[..PAGE].fill(0xcc);
    buf[PAGE..2 * PAGE].fill(0x00);
    edu_roundtrip_dma(
        &vfio,
        &bar0,
        EXPLICIT_IOVA,
        EXPLICIT_IOVA + PAGE as u64,
        PAGE,
        true,
    );
    if buf[PAGE] != 0xcc || buf[2 * PAGE - 1] != 0xcc {
        fail(240, b"parent lost DMA coherence after fork()");
    }
    // Single-process mprotect(RW) on DMA-pinned buffer must NOT flip PTE to CoW!
    if raw::mprotect(buf_addr as u64, (2 * PAGE) as u64, PROT_READ | PROT_WRITE) != 0 {
        fail(240, b"mprotect RW on DMA buffer failed");
    }
    buf[..PAGE].fill(0xdd);
    buf[PAGE..2 * PAGE].fill(0x00);
    edu_roundtrip_dma(
        &vfio,
        &bar0,
        EXPLICIT_IOVA,
        EXPLICIT_IOVA + PAGE as u64,
        PAGE,
        true,
    );
    if buf[PAGE] != 0xdd || buf[2 * PAGE - 1] != 0xdd {
        fail(240, b"mprotect(RW) broke DMA coherence on pinned page");
    }

    // 6b. SMP MSI target_cpu preservation across reset(false) + multithreaded
    //     disable_irq waking a blocked read_irq_count() waiter with EINVAL.
    vfio.disable_irq()
        .unwrap_or_else(|_| fail(240, b"disable_irq CPU 0"));
    let _irq_cpu1 = vfio
        .enable_irq(1)
        .unwrap_or_else(|_| fail(240, b"enable_irq CPU 1"));
    edu_roundtrip_dma(
        &vfio,
        &bar0,
        EXPLICIT_IOVA,
        EXPLICIT_IOVA + PAGE as u64,
        PAGE,
        true,
    );
    vfio.reset(false)
        .unwrap_or_else(|_| fail(240, b"reset(false) with CPU 1 MSI"));
    edu_roundtrip_dma(
        &vfio,
        &bar0,
        EXPLICIT_IOVA,
        EXPLICIT_IOVA + PAGE as u64,
        PAGE,
        true,
    );
    let shared_fd = vfio.fd();
    let waiter = thread::spawn(move || {
        let mut raw_buf = [0u8; 8];
        raw::read(shared_fd, &mut raw_buf)
    })
    .unwrap_or_else(|_| fail(240, b"spawn MSI waiter thread"));
    time::sleep(15 * time::NANOS_PER_MILLISECOND);
    vfio.disable_irq()
        .unwrap_or_else(|_| fail(240, b"disable_irq to wake waiter"));
    let wait_res = waiter.join();
    if libsaeos::errno::check(wait_res) != Err(Errno::EINVAL) {
        fail(240, b"disable_irq did not wake blocked read with EINVAL");
    }
    let _ = vfio
        .enable_irq(0)
        .unwrap_or_else(|_| fail(240, b"re-enable IRQ on CPU 0"));

    // Unmap user VMA BEFORE dma_unmap: pinned frames must stay valid until dma_unmap!
    let _ = munmap(buf_addr as u64, (2 * PAGE) as u64);
    edu_roundtrip_dma(
        &vfio,
        &bar0,
        EXPLICIT_IOVA,
        EXPLICIT_IOVA + PAGE as u64,
        PAGE,
        false,
    );
    vfio.dma_unmap(EXPLICIT_IOVA, (2 * PAGE) as u64)
        .unwrap_or_else(|_| fail(241, b"dma_unmap"));

    // 7. Hardware DMA fault containment + un-polled quarantine + reset recovery!
    // Must stay within edu's 36-bit dma_mask (0xfffffffff) and VT-d 39-bit AW so
    // edu actually issues the PCIe DMA transaction to the IOMMU.
    const BAD_IOVA: u64 = 0x5_0000_0000;
    bar0.write64(EDU_DMA_SRC, BAD_IOVA);
    bar0.write64(EDU_DMA_DST, EDU_DEV_BUF);
    bar0.write64(EDU_DMA_COUNT, 4);
    bar0.write32(EDU_DMA_CMD, EDU_DMA_START);
    edu_wait_dma_idle(&bar0);

    // Immediately call dma_map WITHOUT calling faults() or poll() first:
    // dma_map must drain hardware faults and fail with EIO!
    let tmp = mmap_anonymous(0, (2 * PAGE) as u64, PROT_READ | PROT_WRITE, 0);
    if tmp <= 0 {
        fail(247, b"mmap post-fault buffer");
    }
    if vfio.dma_map(
        EXPLICIT_IOVA,
        tmp as u64,
        (2 * PAGE) as u64,
        abi::DMA_READ | abi::DMA_WRITE,
    ) != Err(Errno::EIO)
    {
        fail(248, b"un-polled dma_map succeeded after hardware DMA fault");
    }

    // Verify GET_FAULTS metadata & POLLERR on the quarantined container.
    let f = vfio.faults().unwrap_or_else(|_| fail(242, b"get faults"));
    if !f.quarantined || f.fault_count < 1 {
        fail(244, b"IOMMU fault / quarantine not detected");
    }
    let iova_ok = match info.backend {
        abi::BACKEND_INTEL_VTD => (f.last_iova & !0xfff) == BAD_IOVA,
        abi::BACKEND_AMD_VI => f.last_iova == 0 || (f.last_iova & !0xfff) == BAD_IOVA,
        _ => false,
    };
    if f.has_last && !iova_ok {
        fail(243, b"fault IOVA did not match BAD_IOVA");
    }
    let revents = vfio
        .poll_events(0)
        .unwrap_or_else(|_| fail(245, b"poll on quarantined fd"));
    if revents & POLLERR == 0 {
        fail(246, b"poll did not report POLLERR when quarantined");
    }

    // Reset device + clear quarantine and confirm DMA works again.
    vfio.reset(true)
        .unwrap_or_else(|_| fail(249, b"vfio reset"));
    if vfio
        .faults()
        .unwrap_or_else(|_| fail(250, b"faults after reset"))
        .quarantined
    {
        fail(251, b"quarantine still set after reset(true)");
    }
    let tmp_slice = unsafe { core::slice::from_raw_parts_mut(tmp as usize as *mut u8, 2 * PAGE) };
    for (i, b) in tmp_slice[..PAGE].iter_mut().enumerate() {
        *b = ((i.wrapping_mul(13)) ^ 0x5a) as u8;
    }
    tmp_slice[PAGE..2 * PAGE].fill(0);
    vfio.dma_map(
        EXPLICIT_IOVA,
        tmp as u64,
        (2 * PAGE) as u64,
        abi::DMA_READ | abi::DMA_WRITE,
    )
    .unwrap_or_else(|_| fail(252, b"dma_map after reset"));
    edu_roundtrip_dma(
        &vfio,
        &bar0,
        EXPLICIT_IOVA,
        EXPLICIT_IOVA + PAGE as u64,
        PAGE,
        true,
    );
    if tmp_slice[..PAGE] != tmp_slice[PAGE..2 * PAGE] {
        fail(253, b"post-reset DMA data mismatch");
    }
    vfio.dma_unmap(EXPLICIT_IOVA, (2 * PAGE) as u64)
        .unwrap_or_else(|_| fail(254, b"post-reset dma_unmap"));
    let _ = munmap(tmp as u64, (2 * PAGE) as u64);

    // 7b. Close /dev/vfio fd BEFORE munmap(bar0) (reproduces C1 deferred drop!):
    //     dropping `bar0` triggers the final `Arc<VfioInner>::drop` from inside
    //     `munmap`, which MUST run outside `OWNED` and `AddressSpace.state`.
    drop(vfio);
    drop(bar0);
    if !fs::read_to_string("/proc/iommu")
        .unwrap_or_default()
        .contains("vfio_domains: 0")
    {
        fail(254, b"close-before-munmap did not tear down vfio_domain");
    }

    // 8. SIGKILL crash recovery: child binds edu, maps BAR 0, pins 16 pages,
    //    enables MSI, and gets SIGKILLed; parent rebinds edu cleanly!
    let victim = fork();
    if victim < 0 {
        fail(255, b"fork victim");
    }
    if victim == 0 {
        let v = VfioDevice::open().unwrap_or_else(|_| exit(80));
        let b = v
            .bind_pci(edu.seg, edu.bus, edu.dev, edu.func)
            .unwrap_or_else(|_| exit(81));
        let _bar = v.map_bar(0, b.bars[0].size).unwrap_or_else(|_| exit(82));
        let mem = mmap_anonymous(0, (16 * PAGE) as u64, PROT_READ | PROT_WRITE, 0);
        if mem <= 0 {
            exit(83);
        }
        v.dma_map(
            0x3_0000_0000,
            mem as u64,
            (16 * PAGE) as u64,
            abi::DMA_READ | abi::DMA_WRITE,
        )
        .unwrap_or_else(|_| exit(84));
        let _ = v.enable_irq(0).unwrap_or_else(|_| exit(85));
        // Hold session open until parent sends SIGKILL.
        loop {
            time::sleep(100 * time::NANOS_PER_MILLISECOND);
        }
    }

    // Give victim time to bind & pin, then SIGKILL it.
    let mut victim_bound = false;
    for _ in 0..100 {
        if let Ok(proc_iommu) = fs::read_to_string("/proc/iommu")
            && proc_iommu.contains("vfio_domains: 1")
        {
            victim_bound = true;
            break;
        }
        time::sleep(5 * time::NANOS_PER_MILLISECOND);
    }
    if !victim_bound {
        fail(256, b"victim never bound VFIO domain");
    }
    let _ = process::terminate_child(victim as u64);
    let mut vstatus = 0i32;
    if wait4(victim, &mut vstatus, 0) != victim || killed_by(vstatus) != Some(9) {
        fail(257, b"victim was not killed by SIGKILL");
    }

    // Verify /proc/iommu shows 0 active VFIO domains after victim teardown.
    let proc_iommu: String = fs::read_to_string("/proc/iommu").unwrap_or_default();
    if !proc_iommu.contains("vfio_domains: 0") {
        fail(258, b"stray vfio_domain remained after SIGKILL");
    }

    // Immediately re-bind edu and run one final clean DMA round!
    let vfio2 = VfioDevice::open().unwrap_or_else(|_| fail(259, b"reopen /dev/vfio"));
    let bind2 = vfio2
        .bind_pci(edu.seg, edu.bus, edu.dev, edu.func)
        .unwrap_or_else(|_| fail(260, b"rebind edu after SIGKILL"));
    let bar2 = vfio2
        .map_bar(0, bind2.bars[0].size)
        .unwrap_or_else(|_| fail(261, b"remap BAR 0 after SIGKILL"));
    let mem2 = mmap_anonymous(0, (2 * PAGE) as u64, PROT_READ | PROT_WRITE, 0);
    if mem2 <= 0 {
        fail(262, b"mmap final DMA buffer");
    }
    let s2 = unsafe { core::slice::from_raw_parts_mut(mem2 as usize as *mut u8, 2 * PAGE) };
    s2[..PAGE].fill(0x7e);
    s2[PAGE..2 * PAGE].fill(0);
    vfio2
        .dma_map(
            0x4_0000_0000,
            mem2 as u64,
            (2 * PAGE) as u64,
            abi::DMA_READ | abi::DMA_WRITE,
        )
        .unwrap_or_else(|_| fail(263, b"final dma_map"));
    edu_roundtrip_dma(
        &vfio2,
        &bar2,
        0x4_0000_0000,
        0x4_0000_0000 + PAGE as u64,
        PAGE,
        false,
    );
    if s2[..PAGE] != s2[PAGE..2 * PAGE] {
        fail(264, b"final DMA data mismatch");
    }
    vfio2
        .dma_unmap(0x4_0000_0000, (2 * PAGE) as u64)
        .unwrap_or_else(|_| fail(265, b"final dma_unmap"));
    let _ = munmap(mem2 as u64, (2 * PAGE) as u64);

    say(b"usertest: vfio PASS\n");
    0
}
