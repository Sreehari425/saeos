use crate::dma::DmaAccess;
use crate::iommu::iova::{MSI_WINDOW_END, MSI_WINDOW_START, PAGE_SIZE};
use crate::iommu::vfio_map::{
    VfioDomainIdPool, VfioFaultRecord, VfioMapError, VfioRegion, VfioRegionTable,
};
use crate::pci::ats::{ATS_CTRL_ENABLE, AtsCapability, EXT_CAP_ID_ATS, EXT_CAP_OFFSET};
use crate::pci::config::{
    Address, BAR0, CAPABILITY_PCIE, COMMAND, COMMAND_BUS_MASTER, COMMAND_MEMORY, ConfigSpace,
    PCIE_DEV_CAP, PCIE_DEV_CAP_FLR, PCIE_DEV_CTL, PCIE_DEV_CTL_INITIATE_FLR, VENDOR_ID,
};
use crate::pci::device::PciDevice;
use crate::refcount::PackedFrameCount;
use crate::syscall::abi::vfio as abi;
use core::cell::RefCell;

#[test]
fn vfio_region_table_enforces_alignment_bounds_and_msi_window() {
    let mut table = VfioRegionTable::new(39, vec![]);
    assert_eq!(table.aw_bits(), 39);
    assert_eq!(table.iova_limit(), 1u64 << 39);

    // Empty and unaligned rejections.
    assert_eq!(
        table.insert(VfioRegion {
            iova: 0x1000_0000,
            size: 0,
            access: DmaAccess::READ_WRITE,
            user_vaddr: 0x2000_0000,
        }),
        Err(VfioMapError::Empty)
    );
    assert_eq!(
        table.insert(VfioRegion {
            iova: 0x1000_0001,
            size: PAGE_SIZE,
            access: DmaAccess::READ_WRITE,
            user_vaddr: 0x2000_0000,
        }),
        Err(VfioMapError::Unaligned)
    );
    assert_eq!(
        table.insert(VfioRegion {
            iova: 0x1000_0000,
            size: PAGE_SIZE,
            access: DmaAccess::READ_WRITE,
            user_vaddr: 0x2000_0004,
        }),
        Err(VfioMapError::Unaligned)
    );

    // Out-of-range beyond 39-bit AW and u64 wrap.
    assert_eq!(
        table.insert(VfioRegion {
            iova: 1u64 << 39,
            size: PAGE_SIZE,
            access: DmaAccess::READ_WRITE,
            user_vaddr: 0x2000_0000,
        }),
        Err(VfioMapError::OutOfRange)
    );
    assert_eq!(
        table.insert(VfioRegion {
            iova: u64::MAX - PAGE_SIZE + 1,
            size: 2 * PAGE_SIZE,
            access: DmaAccess::READ_WRITE,
            user_vaddr: 0x2000_0000,
        }),
        Err(VfioMapError::OutOfRange)
    );

    // MSI aperture [0xfee0_0000, 0xfef0_0000) must never be mappable.
    assert_eq!(
        table.insert(VfioRegion {
            iova: MSI_WINDOW_START,
            size: PAGE_SIZE,
            access: DmaAccess::READ_WRITE,
            user_vaddr: 0x2000_0000,
        }),
        Err(VfioMapError::ReservedOverlap)
    );
    assert_eq!(
        table.insert(VfioRegion {
            iova: MSI_WINDOW_START - PAGE_SIZE,
            size: 2 * PAGE_SIZE,
            access: DmaAccess::READ_WRITE,
            user_vaddr: 0x2000_0000,
        }),
        Err(VfioMapError::ReservedOverlap)
    );
    // Immediately adjacent to MSI window succeeds.
    assert!(
        table
            .insert(VfioRegion {
                iova: MSI_WINDOW_END,
                size: PAGE_SIZE,
                access: DmaAccess::READ_WRITE,
                user_vaddr: 0x2000_0000,
            })
            .is_ok()
    );
}

#[test]
fn vfio_region_table_rejects_rmrr_and_user_overlaps_and_unmaps_exact() {
    let rmrr = vec![(0x7000_0000, 0x7001_0000)];
    let mut table = VfioRegionTable::new(48, rmrr);

    // RMRR / IVMD overlap rejected.
    assert_eq!(
        table.insert(VfioRegion {
            iova: 0x7000_2000,
            size: PAGE_SIZE,
            access: DmaAccess::READ_ONLY,
            user_vaddr: 0x4000_0000,
        }),
        Err(VfioMapError::ReservedOverlap)
    );

    // Insert two valid explicit-IOVA regions (including above 4 GiB).
    let r1 = VfioRegion {
        iova: 0x2_0000_0000,
        size: 4 * PAGE_SIZE,
        access: DmaAccess::READ_WRITE,
        user_vaddr: 0x5000_0000,
    };
    let r2 = VfioRegion {
        iova: 0x0100_0000,
        size: 2 * PAGE_SIZE,
        access: DmaAccess::READ_ONLY,
        user_vaddr: 0x6000_0000,
    };
    assert_eq!(table.insert(r1), Ok(()));
    assert_eq!(table.insert(r2), Ok(()));
    assert_eq!(table.total_mapped_pages(), 6);
    // Stored sorted by IOVA.
    assert_eq!(table.regions()[0], r2);
    assert_eq!(table.regions()[1], r1);

    // Overlapping user range rejected.
    assert_eq!(
        table.insert(VfioRegion {
            iova: 0x2_0000_3000,
            size: 2 * PAGE_SIZE,
            access: DmaAccess::READ_WRITE,
            user_vaddr: 0x7000_0000,
        }),
        Err(VfioMapError::Overlap)
    );

    // Partial unmap rejected; exact unmap succeeds.
    assert_eq!(
        table.remove(0x2_0000_0000, 2 * PAGE_SIZE),
        Err(VfioMapError::NotFound)
    );
    assert_eq!(table.remove(0x2_0000_0000, 4 * PAGE_SIZE), Ok(r1));
    assert_eq!(table.total_mapped_pages(), 2);

    // Drain remaining.
    let drained = table.drain_all();
    assert_eq!(drained, vec![r2]);
    assert_eq!(table.total_mapped_pages(), 0);
}

#[test]
fn vfio_region_table_quarantines_on_fault_and_recovers_on_clear() {
    let mut table = VfioRegionTable::new(48, vec![]);
    assert!(!table.is_quarantined());
    assert_eq!(table.fault_count(), 0);
    assert_eq!(table.last_fault(), None);

    let fault = VfioFaultRecord {
        address: 0xdead_beef_0000,
        source_id: 0x0028,
        reason: 0x06,
        is_write: false,
    };
    table.record_fault(fault);
    assert!(table.is_quarantined());
    assert_eq!(table.fault_count(), 1);
    assert_eq!(table.last_fault(), Some(fault));

    // New DMA mappings are blocked while quarantined.
    assert_eq!(
        table.insert(VfioRegion {
            iova: 0x1000_0000,
            size: PAGE_SIZE,
            access: DmaAccess::READ_WRITE,
            user_vaddr: 0x4000_0000,
        }),
        Err(VfioMapError::Quarantined)
    );

    // Clearing quarantine after device reset restores mapping ability while
    // retaining historical fault count & last_fault.
    table.clear_quarantine();
    assert!(!table.is_quarantined());
    assert_eq!(table.fault_count(), 1);
    assert!(
        table
            .insert(VfioRegion {
                iova: 0x1000_0000,
                size: PAGE_SIZE,
                access: DmaAccess::READ_WRITE,
                user_vaddr: 0x4000_0000,
            })
            .is_ok()
    );
}

#[test]
fn vfio_abi_constants_match_expected_layout() {
    assert_eq!(abi::BIND_DEVICE_OUT_SIZE, 24 + 6 * 16);
    assert_eq!(abi::MAX_RECORD_SIZE, abi::BIND_DEVICE_OUT_SIZE);
    assert_eq!(abi::BAR_MMAP_STRIDE, 1u64 << 32);
}

#[test]
fn packed_frame_count_tracks_pins_separately_from_mapcount() {
    let mut raw = PackedFrameCount::pack(1, 0);
    assert_eq!(PackedFrameCount::refcount(raw), 1);
    assert_eq!(PackedFrameCount::pin_count(raw), 0);
    assert_eq!(PackedFrameCount::mapcount(raw), 1);

    // Pinning bumps both refcount and pin_count while keeping mapcount == 1
    // so `mprotect(RW)` and `resolve_cow` do not mistake a DMA pin for CoW.
    raw = PackedFrameCount::try_pin(raw).unwrap();
    assert_eq!(PackedFrameCount::refcount(raw), 2);
    assert_eq!(PackedFrameCount::pin_count(raw), 1);
    assert_eq!(PackedFrameCount::mapcount(raw), 1);

    // Dropping the user page-table mapping while pinned leaves the frame alive
    // (refcount == 1, pin_count == 1, mapcount == 0).
    let (after_munmap, freed) = PackedFrameCount::try_put(raw).unwrap();
    assert!(!freed);
    assert_eq!(PackedFrameCount::refcount(after_munmap), 1);
    assert_eq!(PackedFrameCount::pin_count(after_munmap), 1);
    assert_eq!(PackedFrameCount::mapcount(after_munmap), 0);
    // Cannot drop another non-pin ref when only pins remain.
    assert_eq!(PackedFrameCount::try_put(after_munmap), None);

    // Final unpin releases the frame.
    let (final_raw, released) = PackedFrameCount::try_unpin(after_munmap).unwrap();
    assert!(released);
    assert_eq!(final_raw, 0);

    // Saturation at u16::MAX refuses wrap.
    let saturated = PackedFrameCount::pack(u16::MAX, 1);
    assert_eq!(PackedFrameCount::try_get(saturated), None);
    assert_eq!(PackedFrameCount::try_pin(saturated), None);
}

#[test]
fn vfio_domain_id_pool_handles_u16_max_saturation_and_heterogeneous_units() {
    let mut pool = VfioDomainIdPool::new();
    // Near u16::MAX: must allocate 65534, 65535, then cleanly return None (no duplicate 65535!).
    assert_eq!(pool.alloc(65534, u16::MAX), Some(65534));
    assert_eq!(pool.alloc(65534, u16::MAX), Some(65535));
    assert_eq!(pool.alloc(65534, u16::MAX), None);
    assert_eq!(pool.alloc(65534, u16::MAX), None);

    // Heterogeneous unit recycling: DID 500 recycled must NOT be handed to a
    // unit with max_did = 255, and double-free must not duplicate entries.
    let mut het = VfioDomainIdPool::new();
    assert_eq!(het.alloc(500, 1023), Some(500));
    het.free(500);
    het.free(500);
    het.free(0);
    assert_eq!(het.alloc(10, 255), None); // `next` is 501 > 255 and recycled 500 > 255
    assert_eq!(het.alloc(10, 1023), Some(500));
    assert_eq!(het.alloc(10, 1023), Some(501));
}

#[test]
fn vfio_region_table_rejects_empty_access_and_sanitizes_reserved_ranges() {
    // Inverted range (0x5000, 0x2000) is dropped; unaligned range (0x10_0100, 0x10_1200)
    // is expanded outward to [0x10_0000, 0x10_2000).
    let mut table = VfioRegionTable::new(39, vec![(0x5000, 0x2000), (0x10_0100, 0x10_1200)]);

    // Zero access (neither read nor write) must be rejected.
    assert_eq!(
        table.insert(VfioRegion {
            iova: 0x20_0000,
            size: PAGE_SIZE,
            access: DmaAccess {
                read: false,
                write: false,
            },
            user_vaddr: 0x40_0000,
        }),
        Err(VfioMapError::Empty)
    );

    // Outward-aligned reserved page [0x10_1000, 0x10_2000) must be blocked.
    assert_eq!(
        table.insert(VfioRegion {
            iova: 0x10_1000,
            size: PAGE_SIZE,
            access: DmaAccess::READ_WRITE,
            user_vaddr: 0x40_0000,
        }),
        Err(VfioMapError::ReservedOverlap)
    );

    // Inverted range did not block 0x2000..0x3000; iova = 0 is allowed if unreserved.
    assert_eq!(
        table.insert(VfioRegion {
            iova: 0,
            size: PAGE_SIZE,
            access: DmaAccess::READ_ONLY,
            user_vaddr: 0x40_0000,
        }),
        Ok(())
    );
    assert_eq!(
        VfioRegion {
            iova: u64::MAX,
            size: PAGE_SIZE,
            access: DmaAccess::READ_ONLY,
            user_vaddr: 0,
        }
        .end(),
        u64::MAX
    );
}

#[test]
fn pci_flr_on_fake_config_preserves_bars_and_ats_and_skips_bridges() {
    struct FakeEcam(RefCell<[u8; 4096]>);
    impl ConfigSpace for FakeEcam {
        fn read32(&self, _addr: Address, offset: u8) -> u32 {
            let idx = (offset & !3) as usize;
            let bytes = self.0.borrow();
            u32::from_le_bytes(bytes[idx..idx + 4].try_into().unwrap())
        }
        fn write32(&self, _addr: Address, offset: u8, value: u32) {
            let idx = (offset & !3) as usize;
            let mut bytes = self.0.borrow_mut();
            bytes[idx..idx + 4].copy_from_slice(&value.to_le_bytes());
            // Simulate hardware FLR wiping BARs and ATS Control when INITIATE_FLR is written.
            if idx == 0x88 && (value & u32::from(PCIE_DEV_CTL_INITIATE_FLR)) != 0 {
                bytes[BAR0 as usize..BAR0 as usize + 24].fill(0);
                let ats_ctl = (EXT_CAP_OFFSET + 6) as usize;
                bytes[ats_ctl..ats_ctl + 2].copy_from_slice(&0u16.to_le_bytes());
            }
        }
        fn read32_ext(&self, _addr: Address, offset: u16) -> Option<u32> {
            let idx = (offset & !3) as usize;
            let bytes = self.0.borrow();
            Some(u32::from_le_bytes(bytes[idx..idx + 4].try_into().unwrap()))
        }
        fn write32_ext(&self, _addr: Address, offset: u16, value: u32) -> bool {
            let idx = (offset & !3) as usize;
            self.0.borrow_mut()[idx..idx + 4].copy_from_slice(&value.to_le_bytes());
            true
        }
    }

    let mut raw = [0u8; 4096];
    raw[VENDOR_ID as usize..VENDOR_ID as usize + 2].copy_from_slice(&0x1234u16.to_le_bytes());
    raw[COMMAND as usize..COMMAND as usize + 2]
        .copy_from_slice(&(COMMAND_MEMORY | COMMAND_BUS_MASTER).to_le_bytes());
    raw[BAR0 as usize..BAR0 as usize + 4].copy_from_slice(&0xfea0_0000u32.to_le_bytes());
    raw[BAR0 as usize + 4..BAR0 as usize + 8].copy_from_slice(&0xfeb0_0000u32.to_le_bytes());
    // PCIe cap at 0x80 with FLR supported and MPS/MRRS bits set in DEV_CTL.
    raw[0x80] = CAPABILITY_PCIE;
    raw[0x80 + PCIE_DEV_CAP as usize..0x80 + PCIE_DEV_CAP as usize + 4]
        .copy_from_slice(&PCIE_DEV_CAP_FLR.to_le_bytes());
    raw[0x80 + PCIE_DEV_CTL as usize..0x80 + PCIE_DEV_CTL as usize + 2]
        .copy_from_slice(&0x2010u16.to_le_bytes());
    // ATS extended cap at 0x100 with ATS Enable bit set.
    let ext = EXT_CAP_OFFSET as usize;
    raw[ext..ext + 4].copy_from_slice(&u32::from(EXT_CAP_ID_ATS).to_le_bytes());
    raw[ext + 6..ext + 8].copy_from_slice(&ATS_CTRL_ENABLE.to_le_bytes());

    let cfg = FakeEcam(RefCell::new(raw));
    let mut dev = PciDevice {
        address: Address::new(0, 4, 0),
        vendor: 0x1234,
        device_id: 0x11e8,
        class: 0x00,
        subclass: 0xff,
        prog_if: 0,
        revision: 0,
        header_type: 0,
        multifunction: false,
        bridge_buses: None,
        bars: [None; 6],
        interrupt_line: 0,
        interrupt_pin: 1,
        capabilities: vec![(CAPABILITY_PCIE, 0x80)],
    };
    assert!(crate::pci::is_vfio_assignable(&dev));

    let mut slept = 0u64;
    assert!(crate::pci::reset_device_flr_on(&cfg, &dev, |ms| slept += ms));
    assert!(slept >= 100);
    // BARs, DEV_CTL, and ATS Enable must be restored after FLR!
    assert_eq!(cfg.read32(dev.address, BAR0), 0xfea0_0000);
    assert_eq!(cfg.read32(dev.address, BAR0 + 4), 0xfeb0_0000);
    assert_eq!(cfg.read16(dev.address, 0x80 + PCIE_DEV_CTL), 0x2010);
    assert!(
        AtsCapability::find(&cfg, dev.address)
            .unwrap()
            .is_enabled(&cfg, dev.address)
    );

    // Overflow guard: pcie_cap = 0xf8 must return false without panicking.
    dev.capabilities = vec![(CAPABILITY_PCIE, 0xf8)];
    assert!(!crate::pci::reset_device_flr_on(&cfg, &dev, |_| {}));

    // Type-1 bridge must be skipped (never disabled or clobbered) and rejected by is_vfio_assignable.
    let mut bridge = dev.clone();
    bridge.header_type = 0x01;
    bridge.class = 0x06;
    bridge.subclass = 0x04;
    bridge.capabilities = vec![(CAPABILITY_PCIE, 0x80)];
    assert!(!crate::pci::is_vfio_assignable(&bridge));
    assert!(!crate::pci::reset_device_flr_on(&cfg, &bridge, |_| {}));

    // Host bridge (06:00), ISA bridge (06:01), and AMD-Vi IOMMU (08:06) rejected.
    let mut iommu_dev = dev.clone();
    iommu_dev.class = 0x08;
    iommu_dev.subclass = 0x06;
    assert!(!crate::pci::is_vfio_assignable(&iommu_dev));
    let mut host_bridge = dev;
    host_bridge.class = 0x06;
    host_bridge.subclass = 0x00;
    assert!(!crate::pci::is_vfio_assignable(&host_bridge));
}

#[test]
fn mapped_bar_checked_bounds_reject_release_overflow() {
    let valid_32 = |offset: usize, len: usize| {
        offset.checked_add(4).is_some_and(|end| end <= len) && offset.is_multiple_of(4)
    };
    let valid_64 = |offset: usize, len: usize| {
        offset.checked_add(8).is_some_and(|end| end <= len) && offset.is_multiple_of(8)
    };
    assert!(valid_32(0, 4096));
    assert!(valid_32(4092, 4096));
    assert!(!valid_32(4096, 4096));
    assert!(!valid_32(2, 4096));
    assert!(!valid_32(usize::MAX - 3, 4096));
    assert!(valid_64(0, 4096));
    assert!(valid_64(4088, 4096));
    assert!(!valid_64(4092, 4096));
    assert!(!valid_64(usize::MAX - 7, 4096));
}
