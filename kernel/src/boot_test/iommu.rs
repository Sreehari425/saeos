//! End-to-end IOMMU DMA remapping boot tests on QEMU's `edu` device (`1234:11e8`).
//!
//! Exercises:
//! 1. Backend/policy discovery and `/proc/iommu` reporting.
//! 2. Non-identity IOVA translation (`device_address != physical_address`) with
//!    full RAM -> device -> RAM data integrity.
//! 3. Drop unmap + IOTLB invalidation + unmapped DMA fault trapping.
//! 4. Read-only DMA mapping enforcement (read succeeds, write faults and leaves
//!    backing RAM untouched).
//! 5. Full physical frame reclamation (including pruned IOMMU page tables).

#[cfg(feature = "iommu")]
mod test {
    use crate::arch::x86_64::iommu::{self, BackendKind, IommuMode};
    use crate::boot_test::{read_file, user};
    use crate::drivers::pci::{self, Enable, MappedBar};
    use crate::mm::dma::{DmaAccess, DmaBuffer, DmaConstraints};
    use crate::{scheduler, serial_println, time};
    use core::ptr::{read_volatile, write_volatile};

    const DMA_SOURCE: u64 = 0x80;
    const DMA_DESTINATION: u64 = 0x88;
    const DMA_COUNT: u64 = 0x90;
    const DMA_COMMAND: u64 = 0x98;
    const DMA_START: u64 = 1 << 0;
    const DMA_TO_RAM: u64 = 1 << 1;
    const DEVICE_BUFFER: u64 = 0x40000;
    const LENGTH: usize = 4096;
    const EDU_LIMIT: u64 = 1 << 28;
    const TIMEOUT_MS: u64 = 2000;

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
        let backend = iommu::backend();
        let mode = iommu::mode();

        let proc_bytes = read_file("/proc/iommu").unwrap_or_default();
        let proc_text = core::str::from_utf8(&proc_bytes).unwrap_or("");
        let proc_header_ok = proc_text.contains("backend: ") && proc_text.contains("mode: ");

        // Verify expected backend/mode when explicitly requested via cmdline.
        let expected_ok = match wanted {
            None => true,
            Some("intel-vtd") => {
                backend == BackendKind::IntelVtd
                    && mode == IommuMode::Strict
                    && proc_text.contains("backend: intel-vtd")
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
                    && proc_text.contains("mode: off")
            }
            Some(other) => {
                serial_println!("boot-test: iommu: unknown saeos.test.iommu={:?}", other);
                false
            }
        };

        if !check("/proc/iommu readable", proc_header_ok)
            | !check("expected backend/mode", expected_ok)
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
            serial_println!(
                "boot-test: iommu backend={} mode={} identity={}",
                backend.as_str(),
                mode.as_str(),
                identity_ok
            );
            return check("direct/passthrough identity address", identity_ok);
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

        let frames_before = user::settled_free_frames();
        let (translation_ok, unmapped_fault_ok, ro_fault_ok) =
            exercise_strict_isolation(base, edu.address);
        let frames_after = user::settled_free_frames();

        serial_println!(
            "boot-test: iommu backend={} mode={} faults={} frames {} -> {}",
            backend.as_str(),
            mode.as_str(),
            iommu::fault_count(),
            frames_before,
            frames_after
        );

        listed_ok
            & translation_ok
            & unmapped_fault_ok
            & ro_fault_ok
            & check("IOMMU frames reclaimed", frames_before == frames_after)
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
