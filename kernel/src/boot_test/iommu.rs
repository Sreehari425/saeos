//! End-to-end IOMMU DMA & Interrupt Remapping boot tests on QEMU's `edu`
//! device (`1234:11e8`).
//!
//! Exercises:
//! 1. Backend/policy discovery, VT-d Queued Invalidation, and `/proc/iommu` reporting.
//! 2. Interrupt Remapping (remapped MSI delivery, remapped config format, and
//!    unremapped/spoofed MSI blocking on both Intel VT-d and AMD-Vi).
//! 3. Non-identity IOVA translation (`device_address != physical_address`) with
//!    full RAM -> device -> RAM data integrity.
//! 4. Drop unmap + IOTLB invalidation + unmapped DMA fault trapping.
//! 5. Read-only DMA mapping enforcement (read succeeds, write faults and leaves
//!    backing RAM untouched).
//! 6. 2 MiB huge I/O page promotion, multi-offset DMA integrity, and clean teardown.
//! 7. Scatter-gather non-contiguous DMA buffer (`DMA_VMAP` + contiguous IOVA)
//!    with cross-page-boundary DMA integrity.
//! 8. Full physical frame reclamation (including pruned IOMMU page tables).

#[cfg(feature = "iommu")]
mod test {
    use crate::arch::x86_64::iommu::{self, BackendKind, IommuMode, vtd_tables};
    use crate::arch::x86_64::{interrupt_controller, vectors};
    use crate::boot_test::{read_file, user};
    use crate::drivers::pci::{self, Enable, MappedBar, device::PciDevice};
    use crate::mm::dma::{DmaAccess, DmaBuffer, DmaConstraints};
    use crate::{scheduler, serial_println, time};
    use core::ptr::{read_volatile, write_volatile};
    use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    const INTERRUPT_STATUS: u64 = 0x24;
    const INTERRUPT_RAISE: u64 = 0x60;
    const INTERRUPT_ACKNOWLEDGE: u64 = 0x64;
    const DMA_SOURCE: u64 = 0x80;
    const DMA_DESTINATION: u64 = 0x88;
    const DMA_COUNT: u64 = 0x90;
    const DMA_COMMAND: u64 = 0x98;
    const DMA_START: u64 = 1 << 0;
    const DMA_TO_RAM: u64 = 1 << 1;
    const DEVICE_BUFFER: u64 = 0x40000;
    const LENGTH: usize = 4096;
    const HUGE_2M: usize = 2 * 1024 * 1024;
    const EDU_LIMIT: u64 = 1 << 28;
    const TIMEOUT_MS: u64 = 2000;

    static IR_TEST_BASE: AtomicU64 = AtomicU64::new(0);
    static IR_TEST_HITS: AtomicUsize = AtomicUsize::new(0);
    static IR_SPOOF_HITS: AtomicUsize = AtomicUsize::new(0);

    fn ir_test_irq(_vector: u8) {
        let base = IR_TEST_BASE.load(Ordering::Relaxed);
        if base != 0 {
            let status = unsafe { read_volatile((base + INTERRUPT_STATUS) as *const u32) };
            unsafe { write_volatile((base + INTERRUPT_ACKNOWLEDGE) as *mut u32, status) };
        }
        IR_TEST_HITS.fetch_add(1, Ordering::Release);
    }

    fn ir_spoof_irq(_vector: u8) {
        let base = IR_TEST_BASE.load(Ordering::Relaxed);
        if base != 0 {
            let status = unsafe { read_volatile((base + INTERRUPT_STATUS) as *const u32) };
            unsafe { write_volatile((base + INTERRUPT_ACKNOWLEDGE) as *mut u32, status) };
        }
        IR_SPOOF_HITS.fetch_add(1, Ordering::Release);
    }

    fn write32(base: u64, offset: u64, value: u32) {
        unsafe { write_volatile((base + offset) as *mut u32, value) }
    }

    fn read64(base: u64, offset: u64) -> u64 {
        unsafe { read_volatile((base + offset) as *const u64) }
    }

    fn write64(base: u64, offset: u64, value: u64) {
        unsafe { write_volatile((base + offset) as *mut u64, value) }
    }

    fn run_dma(base: u64, source: u64, destination: u64, command: u64) -> bool {
        run_dma_len(base, source, destination, LENGTH as u64, command)
    }

    fn run_dma_len(base: u64, source: u64, destination: u64, count: u64, command: u64) -> bool {
        write64(base, DMA_SOURCE, source);
        write64(base, DMA_DESTINATION, destination);
        write64(base, DMA_COUNT, count);
        write64(base, DMA_COMMAND, DMA_START | command);
        let deadline = time::ticks().saturating_add(TIMEOUT_MS);
        while read64(base, DMA_COMMAND) & DMA_START != 0 {
            if time::ticks() >= deadline {
                return false;
            }
            scheduler::sleep_ms(1);
        }
        true
    }

    fn wait_for_fault(before: u64) -> bool {
        let deadline = time::ticks().saturating_add(500);
        loop {
            iommu::poll_faults();
            if iommu::fault_count() > before {
                return true;
            }
            if time::ticks() >= deadline {
                return false;
            }
            scheduler::sleep_ms(2);
        }
    }

    fn check(name: &str, passed: bool) -> bool {
        if !passed {
            serial_println!("boot-test: iommu: {} FAILED", name);
        }
        passed
    }

    pub fn iommu_test() -> bool {
        let wanted = crate::cmdline::params().get("saeos.test.iommu");
        let wanted_ir = crate::cmdline::params().get("saeos.test.iommu.intremap");
        let backend = iommu::backend();
        let mode = iommu::mode();
        let ir_active = iommu::intremap_enabled();
        let qi_active = iommu::queued_invalidation_enabled();

        let proc_bytes = read_file("/proc/iommu").unwrap_or_default();
        let proc_text = core::str::from_utf8(&proc_bytes).unwrap_or("");
        let proc_header_ok = proc_text.contains("backend: ")
            && proc_text.contains("mode: ")
            && proc_text.contains("intremap: ");

        // Verify expected backend/mode when explicitly requested via cmdline.
        let expected_ok = match wanted {
            None => true,
            Some("intel-vtd") => {
                backend == BackendKind::IntelVtd
                    && mode == IommuMode::Strict
                    && qi_active
                    && proc_text.contains("backend: intel-vtd")
                    && proc_text.contains("queued_invalidation: on")
            }
            Some("amd-vi") => {
                backend == BackendKind::AmdVi
                    && mode == IommuMode::Strict
                    && proc_text.contains("backend: amd-vi")
            }
            Some("passthrough") => {
                backend != BackendKind::None
                    && mode == IommuMode::Passthrough
                    && proc_text.contains("mode: passthrough")
            }
            Some("off") => {
                backend == BackendKind::None
                    && mode == IommuMode::Off
                    && !ir_active
                    && proc_text.contains("mode: off")
            }
            Some(other) => {
                serial_println!("boot-test: iommu: unknown saeos.test.iommu={:?}", other);
                false
            }
        };

        let expected_ir_ok = match wanted_ir {
            None => true,
            Some("on") => ir_active && proc_text.contains("intremap: on"),
            Some("off") => !ir_active && proc_text.contains("intremap: off"),
            Some(other) => {
                serial_println!(
                    "boot-test: iommu: unknown saeos.test.iommu.intremap={:?}",
                    other
                );
                false
            }
        };

        if !check("/proc/iommu readable", proc_header_ok)
            | !check("expected backend/mode", expected_ok)
            | !check("expected intremap state", expected_ir_ok)
        {
            return false;
        }

        // If no IOMMU is active (e.g. i440fx or saeos.iommu=off), verify direct identity.
        if backend == BackendKind::None || mode != IommuMode::Strict {
            let Some(edu) = pci::by_id(0x1234, 0x11e8) else {
                return check("edu device present", false);
            };
            let identity_ok =
                DmaBuffer::new_for_device(edu.address, LENGTH, DmaConstraints::below(EDU_LIMIT))
                    .is_ok_and(|buf| buf.device_address().0 == buf.physical_address().0);
            let ir_ok = if ir_active {
                pci::enable(
                    &edu,
                    Enable {
                        io: false,
                        memory: true,
                        bus_master: true,
                    },
                );
                match pci::map_bar(&edu, 0) {
                    Ok(MappedBar::Memory { address: base, .. }) => exercise_intremap(
                        base,
                        &edu,
                        backend,
                        backend == BackendKind::IntelVtd || wanted_ir == Some("on"),
                    ),
                    _ => check("edu BAR0 mapped for IR", false),
                }
            } else {
                true
            };
            serial_println!(
                "boot-test: iommu backend={} mode={} qi={} ir={} identity={}",
                backend.as_str(),
                mode.as_str(),
                qi_active,
                ir_active,
                identity_ok
            );
            return check("direct/passthrough identity address", identity_ok) & ir_ok;
        }

        let Some(edu) = pci::by_id(0x1234, 0x11e8) else {
            return check("edu device present", false);
        };
        let edu_str = alloc::format!("{}", edu.address);
        let listed_ok = check("edu listed in /proc/iommu", proc_text.contains(&edu_str));

        pci::enable(
            &edu,
            Enable {
                io: false,
                memory: true,
                bus_master: true,
            },
        );
        let Ok(MappedBar::Memory { address: base, .. }) = pci::map_bar(&edu, 0) else {
            return check("edu BAR0 mapped", false);
        };

        let ir_ok = if ir_active {
            exercise_intremap(
                base,
                &edu,
                backend,
                backend == BackendKind::IntelVtd || wanted_ir == Some("on"),
            )
        } else {
            true
        };

        // Warm up one scatter-gather vmap page so any persistent PML4-384 page
        // table allocated on first use is settled before measuring reclamation.
        drop(DmaBuffer::new_scatter_for_device(
            edu.address,
            LENGTH,
            DmaConstraints::below(EDU_LIMIT),
        ));

        let frames_before = user::settled_free_frames();
        let (translation_ok, unmapped_fault_ok, ro_fault_ok) =
            exercise_strict_isolation(base, edu.address);
        let huge_2m_ok = exercise_huge_2m_pages(base, edu.address);
        let scatter_ok = exercise_scatter_gather(base, edu.address);
        let frames_after = user::settled_free_frames();

        serial_println!(
            "boot-test: iommu backend={} mode={} qi={} ir={} irtes={} faults={} frames {} -> {}",
            backend.as_str(),
            mode.as_str(),
            qi_active,
            ir_active,
            iommu::irte_count(),
            iommu::fault_count(),
            frames_before,
            frames_after
        );

        listed_ok
            & ir_ok
            & translation_ok
            & unmapped_fault_ok
            & ro_fault_ok
            & huge_2m_ok
            & scatter_ok
            & check("IOMMU frames reclaimed", frames_before == frames_after)
    }

    /// Exercise Interrupt Remapping end-to-end on `edu`:
    /// 1. Verify `pci::enable_msi` programs remappable MSI format.
    /// 2. Trigger an interrupt and verify CPU delivery through the IRTE.
    /// 3. Overwrite MSI with a raw unremapped physical vector and verify
    ///    hardware blocks the spoofed interrupt (VT-d `CFI=0`, AMD-Vi empty IRTE).
    fn exercise_intremap(
        base: u64,
        edu: &PciDevice,
        backend: BackendKind,
        verify_spoof: bool,
    ) -> bool {
        IR_TEST_BASE.store(base, Ordering::Relaxed);
        IR_TEST_HITS.store(0, Ordering::Release);

        let Ok(msi) = pci::enable_msi(edu, "iommu-ir-test", ir_test_irq) else {
            return check("enable remapped MSI on edu", false);
        };
        let remapped_flag_ok = check("edu MSI marked remapped", msi.is_remapped());
        let msg = pci::read_msi_message(edu);
        let format_ok = check(
            "edu MSI hardware message uses remapped format",
            match (backend, msg) {
                (BackendKind::IntelVtd, Some((addr, data))) => {
                    (addr & 0xfff0_0000) == 0xfee0_0000 && (addr & (1 << 4)) != 0 && data == 0
                }
                (BackendKind::AmdVi, Some((addr, data))) => {
                    (addr & 0xfff0_0000) == pci::msi::MESSAGE_BASE
                        && data == u16::from(msi.vector())
                }
                _ => false,
            },
        );

        // Trigger a legitimate remapped MSI and wait for CPU delivery.
        write32(base, INTERRUPT_RAISE, 0x42);
        let deadline = time::ticks().saturating_add(500);
        while IR_TEST_HITS.load(Ordering::Acquire) == 0 && time::ticks() < deadline {
            scheduler::sleep_ms(1);
        }
        let delivered_ok = check(
            "remapped MSI delivered to CPU",
            IR_TEST_HITS.load(Ordering::Acquire) == 1,
        );

        // Spoofing check:
        // - Intel VT-d: overwrite MSI with (a) an unallocated IRTE handle (200)
        //   and (b) IOAPIC's valid IRTE handle (0, whose SID != edu_rid); both
        //   must be blocked by hardware (`IRTE.P == 0` / `SVT=0b01` SID check).
        // - AMD-Vi: overwrite MSI with raw physical vector `msi.vector()` which
        //   is unmapped in `edu`'s private per-group IRT (`RemapEn == 0`).
        let spoof_blocked_ok = match backend {
            BackendKind::IntelVtd => {
                let edu_rid = edu.address.requester_id();
                iommu::poll_faults();
                let before_unmapped = iommu::fault_count();
                let prog_unmapped =
                    pci::reprogram_msi_raw(edu, vtd_tables::remappable_msi_address(200), 0, 0);
                write32(base, INTERRUPT_RAISE, 0x43);
                let unmapped_faulted = wait_for_fault(before_unmapped);
                let unmapped_reason_ok = iommu::recent_faults()
                    .iter()
                    .any(|f| f.source_id == edu_rid && f.reason == 0x22);
                write32(base, INTERRUPT_ACKNOWLEDGE, 0x43);

                // Cross-device SID spoofing: point `edu` at handle 0 (IOAPIC's IRTE).
                iommu::poll_faults();
                let before_sid = iommu::fault_count();
                let prog_sid =
                    pci::reprogram_msi_raw(edu, vtd_tables::remappable_msi_address(0), 0, 0);
                write32(base, INTERRUPT_RAISE, 0x44);
                let sid_faulted = wait_for_fault(before_sid);
                let sid_reason_ok = iommu::recent_faults()
                    .iter()
                    .any(|f| f.source_id == edu_rid && f.reason == 0x26);
                write32(base, INTERRUPT_ACKNOWLEDGE, 0x44);

                check(
                    "VT-d unmapped IRTE blocked (reason 0x22)",
                    prog_unmapped
                        && unmapped_faulted
                        && unmapped_reason_ok
                        && IR_TEST_HITS.load(Ordering::Acquire) == 1,
                ) & check(
                    "VT-d cross-device SID spoof blocked (reason 0x26)",
                    prog_sid
                        && sid_faulted
                        && sid_reason_ok
                        && IR_TEST_HITS.load(Ordering::Acquire) == 1,
                )
            }
            BackendKind::AmdVi if verify_spoof => {
                // Allocate a second real CPU vector that is NOT installed in
                // `edu`'s private IRT: if IR is active, AMD-Vi must block it
                // (`RemapEn == 0`) so `IR_SPOOF_HITS` stays 0.
                IR_SPOOF_HITS.store(0, Ordering::Release);
                let Some(spoof_vec) = vectors::allocate("iommu-ir-spoof", ir_spoof_irq) else {
                    return check("allocate AMD-Vi spoof test vector", false);
                };
                let dest = interrupt_controller::msi_destination().unwrap_or(0);
                let reprogrammed = pci::reprogram_msi_raw(
                    edu,
                    pci::msi::message_address(dest),
                    0,
                    u16::from(spoof_vec),
                );
                write32(base, INTERRUPT_RAISE, 0x43);
                scheduler::sleep_ms(50);
                let ok = check(
                    "AMD-Vi unmapped/spoofed MSI blocked by private IRT",
                    reprogrammed
                        && IR_SPOOF_HITS.load(Ordering::Acquire) == 0
                        && IR_TEST_HITS.load(Ordering::Acquire) == 1,
                );
                write32(base, INTERRUPT_ACKNOWLEDGE, 0x43);
                // Re-disable before freeing `spoof_vec` (drop of `msi` also disables).
                pci::reprogram_msi_raw(
                    edu,
                    pci::msi::message_address(dest),
                    0,
                    u16::from(msi.vector()),
                );
                vectors::free(spoof_vec);
                ok
            }
            BackendKind::AmdVi => true,
            BackendKind::None => false,
        };
        drop(msi);
        IR_TEST_BASE.store(0, Ordering::Relaxed);

        remapped_flag_ok & format_ok & delivered_ok & spoof_blocked_ok
    }

    /// Exercise 2 MiB huge I/O page promotion, multi-offset DMA round-trips,
    /// and clean teardown on both Intel VT-d (`SP=1`) and AMD-Vi (`NextLevel=0`).
    fn exercise_huge_2m_pages(base: u64, edu_addr: pci::config::Address) -> bool {
        let Ok(mut huge) =
            DmaBuffer::new_for_device(edu_addr, HUGE_2M, DmaConstraints::below(EDU_LIMIT))
        else {
            return check("allocate 2 MiB DMA buffer", false);
        };
        let Ok(dst) = DmaBuffer::new_for_device(edu_addr, LENGTH, DmaConstraints::below(EDU_LIMIT))
        else {
            return check("allocate 2 MiB check buffer", false);
        };

        let aligned_ok = check(
            "2 MiB IOVA is 2 MiB aligned",
            huge.device_address().0.is_multiple_of(HUGE_2M as u64),
        );
        let promoted_ok = check("2 MiB huge I/O page mapped", iommu::mapped_2m_pages() >= 1);

        // Exercise start, middle, and tail 4 KiB slices of the 2 MiB huge page.
        let offsets = [0usize, 1024 * 1024, HUGE_2M - LENGTH];
        let mut data_ok = true;
        for (tag, &off) in offsets.iter().enumerate() {
            let slice = &mut huge.as_mut_slice()[off..off + LENGTH];
            for (i, byte) in slice.iter_mut().enumerate() {
                *byte = (i.wrapping_mul(31).wrapping_add(tag * 17 + 3)) as u8;
            }
            huge.sync_for_device();
            let to_dev = run_dma(base, huge.device_address().0 + off as u64, DEVICE_BUFFER, 0);
            let to_ram = run_dma(base, DEVICE_BUFFER, dst.device_address().0, DMA_TO_RAM);
            dst.sync_for_cpu();
            if !to_dev || !to_ram || &huge.as_slice()[off..off + LENGTH] != dst.as_slice() {
                data_ok = false;
                break;
            }
        }
        let data_ok = check("2 MiB huge page multi-offset DMA round-trip", data_ok);

        drop(dst);
        drop(huge);
        let unmapped_ok = check(
            "2 MiB huge page unmapped cleanly",
            iommu::mapped_2m_pages() == 0,
        );

        aligned_ok & promoted_ok & data_ok & unmapped_ok
    }

    /// Exercise scatter-gather non-contiguous DMA buffers (`DMA_VMAP` + single
    /// contiguous IOVA window) across page boundaries.
    fn exercise_scatter_gather(base: u64, edu_addr: pci::config::Address) -> bool {
        // 5 pages (20 KiB, non-power-of-two) mapped contiguously in IOVA & DMA_VMAP.
        const SG_LEN: usize = 5 * LENGTH;
        let Ok(mut sg) =
            DmaBuffer::new_scatter_for_device(edu_addr, SG_LEN, DmaConstraints::below(EDU_LIMIT))
        else {
            return check("allocate 5-page scatter-gather DMA buffer", false);
        };
        let Ok(dst) = DmaBuffer::new_for_device(edu_addr, LENGTH, DmaConstraints::below(EDU_LIMIT))
        else {
            return check("allocate scatter-gather check buffer", false);
        };

        let scattered_ok = check(
            "buffer is scatter-gather backed (5 frames)",
            sg.is_scattered() && sg.scattered_frames().is_some_and(|f| f.len() == 5),
        );

        for (i, byte) in sg.as_mut_slice().iter_mut().enumerate() {
            *byte = (i.wrapping_mul(29).wrapping_add(11)) as u8;
        }
        sg.sync_for_device();

        // Transfer 4 KiB chunks that straddle physical frame boundaries:
        // page 0->1 (offset 2048) and page 2->3 (offset 2*4096 + 1024).
        let straddle_offsets = [2048usize, 2 * LENGTH + 1024, 4 * LENGTH];
        let mut cross_ok = true;
        for &off in &straddle_offsets {
            let to_dev = run_dma(base, sg.device_address().0 + off as u64, DEVICE_BUFFER, 0);
            let to_ram = run_dma(base, DEVICE_BUFFER, dst.device_address().0, DMA_TO_RAM);
            dst.sync_for_cpu();
            if !to_dev || !to_ram || &sg.as_slice()[off..off + LENGTH] != dst.as_slice() {
                cross_ok = false;
                break;
            }
        }
        let cross_ok = check("scatter-gather cross-page DMA round-trip", cross_ok);

        // Also test DMA writes from device directly into a cross-page scatter slice.
        let write_off = LENGTH + 2048;
        let to_sg = run_dma(
            base,
            DEVICE_BUFFER,
            sg.device_address().0 + write_off as u64,
            DMA_TO_RAM,
        );
        sg.sync_for_cpu();
        let write_ok = check(
            "scatter-gather cross-page DMA write to RAM",
            to_sg && &sg.as_slice()[write_off..write_off + LENGTH] == dst.as_slice(),
        );

        drop(dst);
        drop(sg);

        scattered_ok & cross_ok & write_ok
    }

    fn exercise_strict_isolation(base: u64, edu_addr: pci::config::Address) -> (bool, bool, bool) {
        let edu_rid = edu_addr.requester_id();

        // 1. Non-identity IOVA translation + DMA round-trip.
        let (translation_ok, stale_iova) = match (
            DmaBuffer::new_for_device(edu_addr, LENGTH, DmaConstraints::below(EDU_LIMIT)),
            DmaBuffer::new_for_device(edu_addr, LENGTH, DmaConstraints::below(EDU_LIMIT)),
        ) {
            (Ok(mut src), Ok(dst)) => {
                let non_identity = check(
                    "IOVA differs from physical address",
                    src.device_address().0 != src.physical_address().0
                        && dst.device_address().0 != dst.physical_address().0,
                );
                let within_limit = check(
                    "IOVA within device limit",
                    src.device_address().0 + LENGTH as u64 <= EDU_LIMIT
                        && dst.device_address().0 + LENGTH as u64 <= EDU_LIMIT,
                );
                for (i, byte) in src.as_mut_slice().iter_mut().enumerate() {
                    *byte = (i.wrapping_mul(19).wrapping_add(5)) as u8;
                }
                src.sync_for_device();
                let to_dev = check(
                    "translated DMA to device",
                    run_dma(base, src.device_address().0, DEVICE_BUFFER, 0),
                );
                let to_ram = check(
                    "translated DMA to RAM",
                    run_dma(base, DEVICE_BUFFER, dst.device_address().0, DMA_TO_RAM),
                );
                dst.sync_for_cpu();
                let data_ok = check(
                    "translated DMA round-trip data",
                    src.as_slice() == dst.as_slice(),
                );
                let stale = dst.device_address().0;
                // Dropping `dst` unmaps `stale` and invalidates the IOTLB.
                drop(dst);
                drop(src);
                (
                    non_identity & within_limit & to_dev & to_ram & data_ok,
                    Some(stale),
                )
            }
            _ => (check("allocate translated DMA buffers", false), None),
        };

        // 2. DMA to freshly-dropped (unmapped) IOVA must trigger an IOMMU fault.
        let backend = iommu::backend();
        let unmapped_fault_ok = if let Some(stale) = stale_iova {
            iommu::poll_faults();
            let before = iommu::fault_count();
            let done = run_dma_len(base, DEVICE_BUFFER, stale, 4, DMA_TO_RAM);
            let faulted = wait_for_fault(before);
            let matched = iommu::recent_faults().iter().any(|fault| {
                fault.source_id == edu_rid
                    && match backend {
                        BackendKind::IntelVtd => (fault.address & !0xfff) == (stale & !0xfff),
                        // QEMU's amd-iommu emulation zeros `evt[1]` (the address word) in
                        // IO_PAGE_FAULT entries; verify the exact address whenever populated.
                        BackendKind::AmdVi => {
                            fault.reason == iommu::amdvi_tables::AmdEvent::CODE_IO_PAGE_FAULT
                                && (fault.address == 0
                                    || (fault.address & !0xfff) == (stale & !0xfff))
                        }
                        BackendKind::None => false,
                    }
            });
            check("unmapped DMA completed/aborted", done)
                & check("unmapped DMA raised fault", faulted)
                & check("unmapped fault matched edu BDF + IOVA", matched)
        } else {
            false
        };

        // 3. Read-only DMA buffer: device writes fault & leave RAM intact, device reads succeed.
        // Test the illegal write before any read so a prior read does not cache
        // the RO entry in QEMU's VT-d IOTLB (where QEMU drops writes silently).
        let ro_fault_ok = match (
            DmaBuffer::new_for_device_with_access(
                edu_addr,
                LENGTH,
                DmaConstraints::below(EDU_LIMIT),
                DmaAccess::READ_ONLY,
            ),
            DmaBuffer::new_for_device(edu_addr, LENGTH, DmaConstraints::below(EDU_LIMIT)),
        ) {
            (Ok(mut ro), Ok(mut rw)) => {
                ro.as_mut_slice().fill(0x5a);
                ro.sync_for_device();

                // Load a different pattern into the device buffer via the RW buffer.
                rw.as_mut_slice().fill(0xa5);
                rw.sync_for_device();
                let seed_ok = check(
                    "seed device buffer",
                    run_dma(base, rw.device_address().0, DEVICE_BUFFER, 0),
                );

                // Attempt an illegal write from device into the read-only IOVA.
                iommu::poll_faults();
                let before_write = iommu::fault_count();
                let write_done =
                    run_dma_len(base, DEVICE_BUFFER, ro.device_address().0, 4, DMA_TO_RAM);
                let write_faulted = wait_for_fault(before_write);
                ro.sync_for_cpu();
                let untouched = check(
                    "read-only buffer RAM untouched after blocked write",
                    ro.as_slice().iter().all(|&b| b == 0x5a),
                );
                let ro_iova = ro.device_address().0;
                let fault_matched = iommu::recent_faults().iter().any(|fault| {
                    fault.source_id == edu_rid
                        && match backend {
                            BackendKind::IntelVtd => {
                                fault.is_write && (fault.address & !0xfff) == (ro_iova & !0xfff)
                            }
                            BackendKind::AmdVi => {
                                fault.reason == iommu::amdvi_tables::AmdEvent::CODE_IO_PAGE_FAULT
                                    && (fault.address == 0
                                        || (fault.address & !0xfff) == (ro_iova & !0xfff))
                            }
                            BackendKind::None => false,
                        }
                });

                // Now verify device reads from the read-only buffer succeed with zero faults
                // and actually copy the 0x5a bytes into `edu` (verified by reading back into `rw`).
                iommu::poll_faults();
                let before_read = iommu::fault_count();
                let read_done = run_dma(base, ro.device_address().0, DEVICE_BUFFER, 0);
                let readback_done = run_dma(base, DEVICE_BUFFER, rw.device_address().0, DMA_TO_RAM);
                rw.sync_for_cpu();
                scheduler::sleep_ms(10);
                iommu::poll_faults();
                let read_ok = check(
                    "read-only buffer DMA read allowed",
                    read_done
                        && readback_done
                        && iommu::fault_count() == before_read
                        && rw.as_slice().iter().all(|&b| b == 0x5a),
                );
                seed_ok
                    & check("blocked write returned", write_done)
                    & check("blocked write raised fault", write_faulted)
                    & check("write fault matched edu BDF + IOVA", fault_matched)
                    & untouched
                    & read_ok
            }
            _ => check("allocate read-only test buffers", false),
        };

        (translation_ok, unmapped_fault_ok, ro_fault_ok)
    }
}

#[cfg(feature = "iommu")]
pub use test::iommu_test;

#[cfg(not(feature = "iommu"))]
pub fn iommu_test() -> bool {
    true
}
