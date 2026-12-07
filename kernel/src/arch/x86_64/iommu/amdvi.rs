//! AMD-Vi (`IVRS`) hardware DMA Remapping backend.

use super::amdvi_tables::{
    AmdCommand, AmdEvent, AmdIrte, AmdIrte128, AmdPte, DeviceTableEntry, ctrl, dev_tab_base_reg,
    efr, reg, ring_base_reg, status,
};
use super::group::IommuGroup;
use super::ivrs::{Ivhd, IvhdDeviceEntry, Ivmd, IvrsTable};
use super::{DmaAccess, FaultEvent, IommuMode, IrHandle, RemappedMsi, record_fault};
use crate::arch::x86_64::{cpu, interrupt_controller};
use crate::drivers::pci::{self, Msi, config::Address, device::PciDevice, msi};
use crate::mm::frame::{self, AllocationConstraints, AllocationOrder, PhysAddr, PhysFrame};
use crate::mm::paging::{map_mmio, phys_to_virt};
use crate::sync::IrqSpinMutex;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

const MAX_WAIT_ITERS: usize = 2_000_000;
/// 256 entries * 16 bytes = 4 KiB (`2^8 = 256`).
const RING_LEN_POWER: u8 = 8;
const RING_ENTRIES: usize = 1 << RING_LEN_POWER;
const RING_BYTES: u64 = (RING_ENTRIES * 16) as u64;
const MAX_EVENT_UNITS: usize = 8;
const PAGE_2M: u64 = 2 * 1024 * 1024;
const PAGES_PER_2M: usize = 512;
const PAGE_1G: u64 = 1024 * 1024 * 1024;
const PAGES_PER_1G: usize = 262_144;
/// Legacy AMD-Vi IRT size: `2^9 = 512` 32-bit IRTEs = 2 KiB (in one 4 KiB page).
const IRT_LEGACY_LEN_POWER: u8 = 9;
/// x2APIC (`GAEn = 1`) IRT size: `2^8 = 256` 128-bit IRTEs = 4 KiB (one page).
const IRT_X2APIC_LEN_POWER: u8 = 8;
/// IVHD `Special` device variety for an IOAPIC.
const IVHD_SPECIAL_IOAPIC: u8 = 1;
/// IVHD `Special` device variety for an MSI-capable HPET.
const IVHD_SPECIAL_HPET: u8 = 2;

#[derive(Clone, Copy)]
struct EventUnitInfo {
    mmio_base: u64,
    event_log_virt: u64,
    unit_index: u8,
    segment: u16,
}

struct EventUnits {
    units: [Option<EventUnitInfo>; MAX_EVENT_UNITS],
    count: usize,
}

impl EventUnits {
    const fn new() -> Self {
        Self {
            units: [None; MAX_EVENT_UNITS],
            count: 0,
        }
    }
}

static EVENT_UNITS: IrqSpinMutex<EventUnits> = IrqSpinMutex::new(EventUnits::new());

fn alloc_zeroed_pages(order: AllocationOrder) -> Option<PhysFrame> {
    let frame = frame::alloc_contiguous_in_range(order, AllocationConstraints::default()).ok()?;
    let ptr = phys_to_virt(PhysAddr(frame.0)).0 as *mut u8;
    unsafe { core::ptr::write_bytes(ptr, 0, order.bytes() as usize) };
    Some(frame)
}

#[inline]
fn read64(base: u64, offset: u64) -> u64 {
    unsafe { read_volatile((base + offset) as *const u64) }
}

#[inline]
fn write64(base: u64, offset: u64, value: u64) {
    unsafe { write_volatile((base + offset) as *mut u64, value) }
}

/// One 4-level (48-bit) AMD-Vi v1 Host I/O Page Table.
pub struct AmdPageTable {
    root: PhysFrame,
    mapped_pages: usize,
    mapped_2m_pages: usize,
    mapped_1g_pages: usize,
}

impl AmdPageTable {
    /// 4-level paging (`DTE.Mode = 4`, 48-bit IOVA).
    pub const LEVELS: u8 = 4;

    pub fn new() -> Option<Self> {
        let root = alloc_zeroed_pages(AllocationOrder::ZERO)?;
        Some(Self {
            root,
            mapped_pages: 0,
            mapped_2m_pages: 0,
            mapped_1g_pages: 0,
        })
    }

    pub fn root_phys(&self) -> u64 {
        self.root.0
    }

    pub fn mapped_pages(&self) -> usize {
        self.mapped_pages
    }

    pub fn mapped_2m_pages(&self) -> usize {
        self.mapped_2m_pages
    }

    pub fn mapped_1g_pages(&self) -> usize {
        self.mapped_1g_pages
    }

    /// Recursively collect every page-table frame owned by this AMD-Vi page
    /// table (including its root) for release outside all IOMMU locks.
    pub fn destroy(self) -> Vec<PhysFrame> {
        fn walk(table_phys: u64, level: usize, out: &mut Vec<PhysFrame>) {
            if level > 0 {
                let entries = AmdPageTable::table_ptr(table_phys);
                for idx in 0..512 {
                    let entry = unsafe { read_volatile(entries.add(idx)) };
                    if entry.is_present() && entry.next_level() != 0 {
                        walk(entry.phys(), level - 1, out);
                    }
                }
            }
            out.push(PhysFrame(table_phys));
        }
        let mut freed = Vec::new();
        walk(self.root.0, (Self::LEVELS as usize) - 1, &mut freed);
        freed
    }

    fn table_ptr(frame_phys: u64) -> *mut AmdPte {
        phys_to_virt(PhysAddr(frame_phys)).0 as *mut AmdPte
    }

    fn level_index(iova: u64, level: usize) -> usize {
        ((iova >> (12 + level * 9)) & 0x1ff) as usize
    }

    fn ensure_dir_child(table_phys: u64, idx: usize, level: usize) -> Result<u64, &'static str> {
        let slot = unsafe { Self::table_ptr(table_phys).add(idx) };
        let entry = unsafe { read_volatile(slot) };
        if entry.is_present() {
            Ok(entry.phys())
        } else {
            let child = alloc_zeroed_pages(AllocationOrder::ZERO)
                .ok_or("amdvi: out of memory for page table")?;
            // Directory at `level` points to child at `level` (AMD-Vi
            // NextLevel = 3 for PML4->PDPT, 2 for PDPT->PD, 1 for PD->PT).
            let dir = AmdPte::directory(child.0, level as u8);
            unsafe { write_volatile(slot, dir) };
            Ok(child.0)
        }
    }

    /// Map `pages` contiguous 4 KiB pages starting at `iova` -> `phys`,
    /// promoting 1 GiB-aligned spans (`allow_1g`) to Level-2 (`NextLevel = 0`)
    /// leaves and 2 MiB-aligned spans (`allow_2m`) to Level-1 (`NextLevel = 0`)
    /// leaves.
    pub fn map_pages(
        &mut self,
        iova: u64,
        phys: u64,
        pages: usize,
        access: DmaAccess,
        allow_1g: bool,
        allow_2m: bool,
    ) -> Result<(), &'static str> {
        let top_level = (Self::LEVELS as usize) - 1;
        let mut done = 0usize;
        while done < pages {
            let rem = pages - done;
            let cur_iova = iova + (done as u64) * 4096;
            let cur_phys = phys + (done as u64) * 4096;

            if allow_1g
                && rem >= PAGES_PER_1G
                && cur_iova.is_multiple_of(PAGE_1G)
                && cur_phys.is_multiple_of(PAGE_1G)
            {
                let mut table_phys = self.root.0;
                for level in (3..=top_level).rev() {
                    let idx = Self::level_index(cur_iova, level);
                    table_phys = match Self::ensure_dir_child(table_phys, idx, level) {
                        Ok(next) => next,
                        Err(err) => {
                            if done > 0 {
                                let _ = self.unmap_pages_inner(iova, done, false);
                            }
                            return Err(err);
                        }
                    };
                }
                let pdpt_idx = Self::level_index(cur_iova, 2);
                let slot = unsafe { Self::table_ptr(table_phys).add(pdpt_idx) };
                let prev = unsafe { read_volatile(slot) };
                if !prev.is_present() {
                    let leaf = AmdPte::leaf_1g(cur_phys, access.read, access.write);
                    unsafe { write_volatile(slot, leaf) };
                    self.mapped_1g_pages += 1;
                    self.mapped_pages += PAGES_PER_1G;
                    done += PAGES_PER_1G;
                    continue;
                }
            }

            if allow_2m
                && rem >= PAGES_PER_2M
                && cur_iova.is_multiple_of(PAGE_2M)
                && cur_phys.is_multiple_of(PAGE_2M)
            {
                let mut table_phys = self.root.0;
                for level in (2..=top_level).rev() {
                    let idx = Self::level_index(cur_iova, level);
                    table_phys = match Self::ensure_dir_child(table_phys, idx, level) {
                        Ok(next) => next,
                        Err(err) => {
                            if done > 0 {
                                let _ = self.unmap_pages_inner(iova, done, false);
                            }
                            return Err(err);
                        }
                    };
                }
                let pd_idx = Self::level_index(cur_iova, 1);
                let slot = unsafe { Self::table_ptr(table_phys).add(pd_idx) };
                let prev = unsafe { read_volatile(slot) };
                if !prev.is_present() {
                    let leaf = AmdPte::leaf_2m(cur_phys, access.read, access.write);
                    unsafe { write_volatile(slot, leaf) };
                    self.mapped_2m_pages += 1;
                    self.mapped_pages += PAGES_PER_2M;
                    done += PAGES_PER_2M;
                    continue;
                }
            }

            let mut table_phys = self.root.0;
            for level in (1..=top_level).rev() {
                let idx = Self::level_index(cur_iova, level);
                table_phys = match Self::ensure_dir_child(table_phys, idx, level) {
                    Ok(next) => next,
                    Err(err) => {
                        if done > 0 {
                            let _ = self.unmap_pages_inner(iova, done, false);
                        }
                        return Err(err);
                    }
                };
            }

            let leaf_idx = Self::level_index(cur_iova, 0);
            let slot = unsafe { Self::table_ptr(table_phys).add(leaf_idx) };
            let prev = unsafe { read_volatile(slot) };
            let leaf = AmdPte::leaf(cur_phys, access.read, access.write);
            unsafe { write_volatile(slot, leaf) };
            if !prev.is_present() {
                self.mapped_pages += 1;
            }
            done += 1;
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    /// Map arbitrary non-contiguous 4 KiB physical `frames` into one contiguous
    /// IOVA window starting at `iova`.
    pub fn map_scatter(
        &mut self,
        iova: u64,
        frames: &[PhysFrame],
        access: DmaAccess,
    ) -> Result<(), &'static str> {
        let top_level = (Self::LEVELS as usize) - 1;
        for (index, &frame) in frames.iter().enumerate() {
            let cur_iova = iova + (index as u64) * 4096;
            let mut table_phys = self.root.0;
            for level in (1..=top_level).rev() {
                let idx = Self::level_index(cur_iova, level);
                table_phys = match Self::ensure_dir_child(table_phys, idx, level) {
                    Ok(next) => next,
                    Err(err) => {
                        if index > 0 {
                            let _ = self.unmap_pages_inner(iova, index, false);
                        }
                        return Err(err);
                    }
                };
            }

            let leaf_idx = Self::level_index(cur_iova, 0);
            let slot = unsafe { Self::table_ptr(table_phys).add(leaf_idx) };
            let prev = unsafe { read_volatile(slot) };
            let leaf = AmdPte::leaf(frame.0, access.read, access.write);
            unsafe { write_volatile(slot, leaf) };
            if !prev.is_present() {
                self.mapped_pages += 1;
            }
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    /// Unmap `pages` 4 KiB pages starting at `iova` (handling 1 GiB, 2 MiB, and
    /// 4 KiB leaves), pruning empty intermediate tables. Returns freed
    /// page-table frames to release after IOTLB flush.
    pub fn unmap_pages(&mut self, iova: u64, pages: usize) -> Vec<PhysFrame> {
        self.unmap_pages_inner(iova, pages, true)
    }

    fn unmap_pages_inner(&mut self, iova: u64, pages: usize, prune: bool) -> Vec<PhysFrame> {
        let top_level = (Self::LEVELS as usize) - 1;
        let mut freed_tables = Vec::new();
        let mut done = 0usize;

        while done < pages {
            let cur_iova = iova + (done as u64) * 4096;
            let mut path = [(0u64, 0usize); 4];
            let mut table_phys = self.root.0;
            let mut reached = true;
            let mut huge_level: Option<usize> = None;

            for level in (1..=top_level).rev() {
                let idx = Self::level_index(cur_iova, level);
                path[level] = (table_phys, idx);
                let entry = unsafe { read_volatile(Self::table_ptr(table_phys).add(idx)) };
                if !entry.is_present() {
                    reached = false;
                    break;
                }
                if (level == 2 || level == 1) && entry.is_leaf() {
                    huge_level = Some(level);
                    break;
                }
                table_phys = entry.phys();
            }

            if !reached {
                done += 1;
                continue;
            }

            let prune_start = match huge_level {
                Some(2) => {
                    let (pdpt_phys, pdpt_idx) = path[2];
                    let pdpt_slot = unsafe { Self::table_ptr(pdpt_phys).add(pdpt_idx) };
                    unsafe { write_volatile(pdpt_slot, AmdPte::EMPTY) };
                    self.mapped_1g_pages = self.mapped_1g_pages.saturating_sub(1);
                    self.mapped_pages = self.mapped_pages.saturating_sub(PAGES_PER_1G);
                    done += PAGES_PER_1G.min(pages - done);
                    2
                }
                Some(1) => {
                    let (pd_phys, pd_idx) = path[1];
                    let pd_slot = unsafe { Self::table_ptr(pd_phys).add(pd_idx) };
                    unsafe { write_volatile(pd_slot, AmdPte::EMPTY) };
                    self.mapped_2m_pages = self.mapped_2m_pages.saturating_sub(1);
                    self.mapped_pages = self.mapped_pages.saturating_sub(PAGES_PER_2M);
                    done += PAGES_PER_2M.min(pages - done);
                    1
                }
                _ => {
                    let leaf_idx = Self::level_index(cur_iova, 0);
                    path[0] = (table_phys, leaf_idx);
                    let leaf_slot = unsafe { Self::table_ptr(table_phys).add(leaf_idx) };
                    if unsafe { read_volatile(leaf_slot) }.is_present() {
                        unsafe { write_volatile(leaf_slot, AmdPte::EMPTY) };
                        self.mapped_pages = self.mapped_pages.saturating_sub(1);
                    }
                    done += 1;
                    0
                }
            };

            if prune {
                for level in prune_start..top_level {
                    let child_phys = path[level].0;
                    if !Self::table_is_empty(child_phys) {
                        break;
                    }
                    let (parent_phys, parent_idx) = path[level + 1];
                    let parent_slot = unsafe { Self::table_ptr(parent_phys).add(parent_idx) };
                    unsafe { write_volatile(parent_slot, AmdPte::EMPTY) };
                    freed_tables.push(PhysFrame(child_phys));
                }
            }
        }

        fence(Ordering::SeqCst);
        freed_tables
    }

    fn table_is_empty(table_phys: u64) -> bool {
        let ptr = Self::table_ptr(table_phys);
        for index in 0..512 {
            if unsafe { read_volatile(ptr.add(index)) }.is_present() {
                return false;
            }
        }
        true
    }
}

/// Per-device/group AMD-Vi Interrupt Remapping Table (either 512 legacy
/// 32-bit IRTEs or 256 128-bit `GAEn = 1` / x2APIC IRTEs, both fitting in
/// a single 4 KiB frame).
struct AmdIrt {
    table: PhysFrame,
    ga_mode: bool,
    used: [u64; 8],
    allocated: usize,
}

impl AmdIrt {
    fn new(ga_mode: bool) -> Option<Self> {
        let table = alloc_zeroed_pages(AllocationOrder::ZERO)?;
        Some(Self {
            table,
            ga_mode,
            used: [0; 8],
            allocated: 0,
        })
    }

    fn phys(&self) -> u64 {
        self.table.0
    }

    fn len_power(&self) -> u8 {
        if self.ga_mode {
            IRT_X2APIC_LEN_POWER
        } else {
            IRT_LEGACY_LEN_POWER
        }
    }

    fn capacity(&self) -> usize {
        1usize << self.len_power()
    }

    /// Reserve and program `IRT[index]`. Returns `false` if the index is out
    /// of range or already allocated.
    fn alloc_fixed_slot(
        &mut self,
        index: u16,
        dest_apic_id: u32,
        vector: u8,
        req_eoi: bool,
    ) -> bool {
        let idx = index as usize;
        if idx >= self.capacity() {
            return false;
        }
        let mask = 1u64 << (idx % 64);
        if self.used[idx / 64] & mask != 0 {
            return false;
        }
        self.used[idx / 64] |= mask;
        self.allocated += 1;
        self.write_entry(index, dest_apic_id, vector, req_eoi);
        true
    }

    fn set_fixed_slot(&mut self, index: u16, dest_apic_id: u32, vector: u8, req_eoi: bool) {
        let idx = index as usize;
        if idx < self.capacity() {
            let mask = 1u64 << (idx % 64);
            if self.used[idx / 64] & mask == 0 {
                self.used[idx / 64] |= mask;
                self.allocated += 1;
            }
            self.write_entry(index, dest_apic_id, vector, req_eoi);
        }
    }

    fn free_slot(&mut self, index: u16) {
        let idx = index as usize;
        if idx < self.capacity() {
            self.clear_entry(index);
            let mask = 1u64 << (idx % 64);
            if self.used[idx / 64] & mask != 0 {
                self.used[idx / 64] &= !mask;
                self.allocated = self.allocated.saturating_sub(1);
            }
        }
    }

    fn read_slot(&self, index: u16) -> Option<(bool, bool, u8)> {
        if (index as usize) >= self.capacity() {
            return None;
        }
        let base = phys_to_virt(PhysAddr(self.table.0)).0;
        if self.ga_mode {
            let slot = unsafe { (base as *const AmdIrte128).add(index as usize) };
            let entry = unsafe {
                AmdIrte128 {
                    low: read_volatile(&raw const (*slot).low),
                    high: read_volatile(&raw const (*slot).high),
                }
            };
            Some((entry.is_enabled(), entry.request_eoi(), entry.vector()))
        } else {
            let slot = unsafe { (base as *const u32).add(index as usize) };
            let entry = AmdIrte(unsafe { read_volatile(slot) });
            Some((entry.is_enabled(), entry.request_eoi(), entry.vector()))
        }
    }

    fn write_entry(&self, index: u16, dest_apic_id: u32, vector: u8, req_eoi: bool) {
        let base = phys_to_virt(PhysAddr(self.table.0)).0;
        if self.ga_mode {
            let entry = AmdIrte128::remapped_x2apic(dest_apic_id, vector, req_eoi);
            let slot = unsafe { (base as *mut AmdIrte128).add(index as usize) };
            unsafe {
                let prev_high = read_volatile(&raw const (*slot).high);
                if prev_high == entry.high {
                    // Single aligned 64-bit write when `high` (vector + dest[31:24]) is unchanged.
                    write_volatile(&raw mut (*slot).low, entry.low);
                } else {
                    write_volatile(&raw mut (*slot).high, entry.high);
                    fence(Ordering::SeqCst);
                    write_volatile(&raw mut (*slot).low, entry.low);
                }
            }
        } else {
            let entry = AmdIrte::remapped(dest_apic_id as u8, vector, req_eoi);
            let slot = unsafe { (base as *mut u32).add(index as usize) };
            unsafe { write_volatile(slot, entry.0) };
        }
        fence(Ordering::SeqCst);
    }

    fn clear_entry(&self, index: u16) {
        let base = phys_to_virt(PhysAddr(self.table.0)).0;
        if self.ga_mode {
            let slot = unsafe { (base as *mut AmdIrte128).add(index as usize) };
            unsafe {
                write_volatile(&raw mut (*slot).low, 0);
                fence(Ordering::SeqCst);
                write_volatile(&raw mut (*slot).high, 0);
            }
        } else {
            let slot = unsafe { (base as *mut u32).add(index as usize) };
            unsafe { write_volatile(slot, AmdIrte::EMPTY.0) };
        }
        fence(Ordering::SeqCst);
    }
}

/// One AMD-Vi IOMMU Hardware Unit (`IVHD`).
pub struct AmdViUnit {
    pub index: u8,
    pub ivhd: Ivhd,
    pub mmio_base: u64,
    pub efr: u64,
    pub ir_enabled: bool,
    pub x2apic_mode: bool,
    dev_table: PhysFrame,
    dev_table_entries: usize,
    cmd_buf: PhysFrame,
    cmd_tail: usize,
    completion_page: PhysFrame,
    completion_seq: u64,
    event_log: PhysFrame,
    group_irts: Vec<(Vec<u16>, AmdIrt)>,
    ioapic_irts: Vec<(u8, u16, AmdIrt)>,
    /// `(ioapic_id, pin, irte_index)` recorded during `setup_ioapic_ir` for live retargeting.
    ioapic_pins: Vec<(u8, u8, u16)>,
    hpet_irts: Vec<(u8, u16, AmdIrt)>,
    _event_msi: Option<Msi>,
    pub event_vector: Option<u8>,
}

impl AmdViUnit {
    fn new(index: u8, ivhd: &Ivhd, devices: &[PciDevice]) -> Result<Self, &'static str> {
        let mmio_base = map_mmio(PhysAddr(ivhd.iommu_base), reg::MMIO_SIZE)?.0;
        let efr = read64(mmio_base, reg::EXT_FEATURES);

        // Size Device Table to cover every discovered PCI bus in this segment,
        // the IOMMU's own bus, and any IVHD Special devices (IOAPIC/HPET).
        let mut max_bus = devices
            .iter()
            .filter(|d| d.address.segment == ivhd.segment)
            .map(|d| d.address.bus)
            .max()
            .unwrap_or(0)
            .max((ivhd.device_id >> 8) as u8)
            .max(1);
        for entry in &ivhd.entries {
            if let IvhdDeviceEntry::Special { dev_id, .. } = *entry {
                max_bus = max_bus.max((dev_id >> 8) as u8);
            }
        }
        let needed_bytes = ((max_bus as usize) + 1) * 256 * 32;
        let dev_table_bytes = needed_bytes
            .next_power_of_two()
            .clamp(4096, 2 * 1024 * 1024);
        let dev_table_order = AllocationOrder((dev_table_bytes / 4096).trailing_zeros() as usize);
        let dev_table =
            alloc_zeroed_pages(dev_table_order).ok_or("amdvi: out of memory for device table")?;
        let dev_table_entries = dev_table_bytes / 32;

        let cmd_buf = alloc_zeroed_pages(AllocationOrder::ZERO)
            .ok_or("amdvi: out of memory for command buffer")?;
        let completion_page = alloc_zeroed_pages(AllocationOrder::ZERO)
            .ok_or("amdvi: out of memory for completion page")?;
        let event_log = alloc_zeroed_pages(AllocationOrder::ZERO)
            .ok_or("amdvi: out of memory for event log")?;

        Ok(Self {
            index,
            ivhd: ivhd.clone(),
            mmio_base,
            efr,
            ir_enabled: false,
            x2apic_mode: false,
            dev_table,
            dev_table_entries,
            cmd_buf,
            cmd_tail: 0,
            completion_page,
            completion_seq: 0,
            event_log,
            group_irts: Vec::new(),
            ioapic_irts: Vec::new(),
            ioapic_pins: Vec::new(),
            hpet_irts: Vec::new(),
            _event_msi: None,
            event_vector: None,
        })
    }

    pub fn efr_supports_x2apic(&self) -> bool {
        (self.efr & efr::XT_SUP) != 0 && (self.efr & efr::GA_SUP) != 0
    }

    pub fn iotlb_supported(&self) -> bool {
        self.ivhd.iotlb_supported()
    }

    pub fn irte_count(&self) -> usize {
        let pci: usize = self.group_irts.iter().map(|(_, irt)| irt.allocated).sum();
        let ioapic: usize = self
            .ioapic_irts
            .iter()
            .map(|(_, _, irt)| irt.allocated)
            .sum();
        let hpet: usize = self.hpet_irts.iter().map(|(_, _, irt)| irt.allocated).sum();
        pci + ioapic + hpet
    }

    fn set_dte(&mut self, dev_id: u16, dte: DeviceTableEntry) -> Result<(), &'static str> {
        let idx = dev_id as usize;
        if idx >= self.dev_table_entries {
            return Err("amdvi: DeviceID exceeds allocated device table");
        }
        let slot = unsafe {
            (phys_to_virt(PhysAddr(self.dev_table.0)).0 as *mut DeviceTableEntry).add(idx)
        };
        unsafe {
            // Write words 1..3 before word 0 (which carries V/TV bits).
            write_volatile(&raw mut (*slot).words[1], dte.words[1]);
            write_volatile(&raw mut (*slot).words[2], dte.words[2]);
            write_volatile(&raw mut (*slot).words[3], dte.words[3]);
            fence(Ordering::SeqCst);
            write_volatile(&raw mut (*slot).words[0], dte.words[0]);
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    fn setup_ioapic_ir(
        &mut self,
        ga_mode: bool,
        configured_rids: &mut Vec<u16>,
    ) -> Result<(), &'static str> {
        let routes = interrupt_controller::ioapic_routes();
        let specials: Vec<(u8, u16)> = self
            .ivhd
            .entries
            .iter()
            .filter_map(|entry| match *entry {
                IvhdDeviceEntry::Special {
                    handle,
                    dev_id,
                    variety,
                } if variety == IVHD_SPECIAL_IOAPIC => Some((handle, dev_id)),
                _ => None,
            })
            .collect();

        for (ioapic_id, ioapic_dev_id) in specials {
            let mut irt = AmdIrt::new(ga_mode).ok_or("amdvi: out of memory for IOAPIC IRT")?;
            for route in routes.iter().filter(|r| r.ioapic_id == ioapic_id) {
                irt.set_fixed_slot(
                    u16::from(route.vector),
                    u32::from(route.dest_apic_id),
                    route.vector,
                    route.level_triggered,
                );

                // In AMD-Vi IR (both legacy and GA/x2APIC), the IOAPIC RTE stays
                // in standard x86 format with `dest = 0` and `vector = irte_index`.
                let mut low = u32::from(route.vector);
                if route.active_low {
                    low |= 1 << 13;
                }
                if route.level_triggered {
                    low |= 1 << 15;
                }
                if route.masked {
                    low |= 1 << 16;
                }
                interrupt_controller::write_ioapic_rte_raw(route.ioapic_id, route.pin, low, 0);
                self.ioapic_pins
                    .push((route.ioapic_id, route.pin, u16::from(route.vector)));
            }
            let dte =
                DeviceTableEntry::blocked(0).with_interrupt_table(irt.phys(), irt.len_power());
            self.set_dte(ioapic_dev_id, dte)?;
            if !configured_rids.contains(&ioapic_dev_id) {
                configured_rids.push(ioapic_dev_id);
            }
            self.ioapic_irts.push((ioapic_id, ioapic_dev_id, irt));
        }
        Ok(())
    }

    fn setup_hpet_ir(
        &mut self,
        ga_mode: bool,
        configured_rids: &mut Vec<u16>,
    ) -> Result<(), &'static str> {
        let specials: Vec<(u8, u16)> = self
            .ivhd
            .entries
            .iter()
            .filter_map(|entry| match *entry {
                IvhdDeviceEntry::Special {
                    handle,
                    dev_id,
                    variety,
                } if variety == IVHD_SPECIAL_HPET => Some((handle, dev_id)),
                _ => None,
            })
            .collect();

        for (hpet_id, hpet_dev_id) in specials {
            let irt = AmdIrt::new(ga_mode).ok_or("amdvi: out of memory for HPET IRT")?;
            let dte =
                DeviceTableEntry::blocked(0).with_interrupt_table(irt.phys(), irt.len_power());
            self.set_dte(hpet_dev_id, dte)?;
            if !configured_rids.contains(&hpet_dev_id) {
                configured_rids.push(hpet_dev_id);
            }
            self.hpet_irts.push((hpet_id, hpet_dev_id, irt));
        }
        Ok(())
    }

    fn enable(
        &mut self,
        devices: &[PciDevice],
        configured_rids: &[u16],
        ir_rids: &[u16],
    ) -> Result<(), &'static str> {
        // Disable cleanly before reprogramming base registers.
        write64(self.mmio_base, reg::CONTROL, 0);

        let dev_table_bytes = self.dev_table_entries * 32;
        write64(
            self.mmio_base,
            reg::DEV_TAB_BASE,
            dev_tab_base_reg(self.dev_table.0, dev_table_bytes),
        );
        write64(
            self.mmio_base,
            reg::CMD_BUF_BASE,
            ring_base_reg(self.cmd_buf.0, RING_LEN_POWER),
        );
        write64(
            self.mmio_base,
            reg::EVT_LOG_BASE,
            ring_base_reg(self.event_log.0, RING_LEN_POWER),
        );

        // Zero ring heads/tails and clear status bits.
        write64(self.mmio_base, reg::EVT_LOG_HEAD, 0);
        write64(self.mmio_base, reg::EVT_LOG_TAIL, 0);
        write64(
            self.mmio_base,
            reg::STATUS,
            status::EVENT_OVERFLOW | status::EVENT_LOG_INT | status::COM_WAIT_INT,
        );
        self.cmd_tail = 0;

        // Register event unit before arming interrupts.
        let event_virt = phys_to_virt(PhysAddr(self.event_log.0)).0;
        {
            let mut table = EVENT_UNITS.lock();
            if table.count < MAX_EVENT_UNITS {
                let slot = table.count;
                table.units[slot] = Some(EventUnitInfo {
                    mmio_base: self.mmio_base,
                    event_log_virt: event_virt,
                    unit_index: self.index,
                    segment: self.ivhd.segment,
                });
                table.count += 1;
            }
        }

        // Enable physical (unremapped) MSI on the AMD IOMMU PCI device itself.
        let mut control = ctrl::IOMMU_EN | ctrl::EVENT_LOG_EN | ctrl::CMD_BUF_EN | ctrl::COHERENT;
        if self.x2apic_mode {
            control |= ctrl::GA_EN | ctrl::XT_EN;
        }
        if let Some(iommu_pci) = devices.iter().find(|d| {
            d.address.segment == self.ivhd.segment
                && d.address.requester_id() == self.ivhd.device_id
        }) && let Ok(msi) = pci::enable_msi_unremapped(iommu_pci, "amdvi-event", amdvi_event_irq)
        {
            self.event_vector = Some(msi.vector());
            self._event_msi = Some(msi);
            control |= ctrl::EVENT_INT_EN;
        }

        write64(self.mmio_base, reg::CONTROL, control);

        // Flush all internal caches AND explicitly invalidate every programmed
        // Device Table Entry and Interrupt Remapping Table.
        let mut init_cmds = Vec::with_capacity(configured_rids.len() + ir_rids.len() + 1);
        init_cmds.push(AmdCommand::invalidate_all());
        for &rid in configured_rids {
            init_cmds.push(AmdCommand::invalidate_devtab_entry(rid));
        }
        for &rid in ir_rids {
            init_cmds.push(AmdCommand::invalidate_interrupt_table(rid));
        }
        // Submit in bounded batches so we never overflow the 256-entry ring.
        for chunk in init_cmds.chunks(64) {
            self.submit_and_wait(chunk)?;
        }
        Ok(())
    }

    /// Submit `INVALIDATE_INTERRUPT_TABLE` for every RID in `group_irts[group_idx]`
    /// using stack-allocated chunks (zero heap allocation under `UnitLock`).
    fn flush_group_irt(&mut self, group_idx: usize) -> Result<(), &'static str> {
        let len = self.group_irts[group_idx].0.len();
        let mut offset = 0usize;
        while offset < len {
            let mut batch = [AmdCommand::default(); 16];
            let count = (len - offset).min(batch.len());
            for (slot, &rid) in batch[..count]
                .iter_mut()
                .zip(self.group_irts[group_idx].0[offset..offset + count].iter())
            {
                *slot = AmdCommand::invalidate_interrupt_table(rid);
            }
            self.submit_and_wait(&batch[..count])?;
            offset += count;
        }
        Ok(())
    }

    pub fn alloc_msi_irte(
        &mut self,
        source_id: u16,
        dest_apic_id: u32,
        vector: u8,
    ) -> Option<RemappedMsi> {
        if !self.ir_enabled {
            return None;
        }
        let unit_index = self.index;
        // Use `index = vector` so each device's private IRT still blocks every
        // unallocated vector (`RemapEn == 0`) while fitting in both legacy
        // (512-entry) and x2APIC (256-entry) IRTs.
        let index = u16::from(vector);
        let group_idx = self
            .group_irts
            .iter()
            .position(|(rids, _)| rids.contains(&source_id))?;
        if !self.group_irts[group_idx]
            .1
            .alloc_fixed_slot(index, dest_apic_id, vector, false)
        {
            return None;
        }
        if let Err(error) = self.flush_group_irt(group_idx) {
            crate::kerror!("iommu: amdvi IRT flush on alloc failed: {}", error);
        }
        Some(RemappedMsi {
            address_low: msi::message_address((dest_apic_id & 0xff) as u8),
            address_high: 0,
            data: index,
            handle: IrHandle {
                unit_index,
                device_id: source_id,
                index,
            },
        })
    }

    pub fn alloc_hpet_irte(
        &mut self,
        hpet_id: u8,
        dest_apic_id: u32,
        vector: u8,
    ) -> Option<RemappedMsi> {
        if !self.ir_enabled {
            return None;
        }
        let unit_index = self.index;
        let index = u16::from(vector);
        let hpet_dev_id = {
            let (_, dev_id, irt) = self
                .hpet_irts
                .iter_mut()
                .find(|(id, _, _)| *id == hpet_id)?;
            if !irt.alloc_fixed_slot(index, dest_apic_id, vector, false) {
                return None;
            }
            *dev_id
        };
        if let Err(error) =
            self.submit_and_wait(&[AmdCommand::invalidate_interrupt_table(hpet_dev_id)])
        {
            crate::kerror!("iommu: amdvi HPET IRT flush on alloc failed: {}", error);
        }
        Some(RemappedMsi {
            address_low: msi::message_address((dest_apic_id & 0xff) as u8),
            address_high: 0,
            data: index,
            handle: IrHandle {
                unit_index,
                device_id: hpet_dev_id,
                index,
            },
        })
    }

    pub fn free_irte(&mut self, source_id: u16, index: u16) {
        if let Some(group_idx) = self
            .group_irts
            .iter()
            .position(|(rids, _)| rids.contains(&source_id))
        {
            self.group_irts[group_idx].1.free_slot(index);
            if let Err(error) = self.flush_group_irt(group_idx) {
                crate::kerror!("iommu: amdvi IRT flush on free failed: {}", error);
            }
        } else if let Some((_, dev_id, irt)) = self
            .hpet_irts
            .iter_mut()
            .find(|(_, dev_id, _)| *dev_id == source_id)
        {
            irt.free_slot(index);
            let dev_id = *dev_id;
            if let Err(error) =
                self.submit_and_wait(&[AmdCommand::invalidate_interrupt_table(dev_id)])
            {
                crate::kerror!("iommu: amdvi HPET IRT flush on free failed: {}", error);
            }
        }
    }

    /// Live-retarget an active AMD-Vi IRTE to `(dest_apic_id, vector)` and
    /// flush the device's Interrupt Remapping Table cache synchronously.
    pub fn set_irte_affinity(
        &mut self,
        source_id: u16,
        index: u16,
        dest_apic_id: u32,
        vector: u8,
    ) -> Result<(), &'static str> {
        if !self.ir_enabled {
            return Err("amdvi: IR not enabled");
        }
        if !self.x2apic_mode && dest_apic_id > u32::from(u8::MAX) {
            return Err("amdvi: legacy IRTE destination exceeds 8-bit APIC ID");
        }
        if let Some(group_idx) = self
            .group_irts
            .iter()
            .position(|(rids, _)| rids.contains(&source_id))
        {
            let (enabled, req_eoi, _) = self.group_irts[group_idx]
                .1
                .read_slot(index)
                .ok_or("amdvi: IRTE index out of range")?;
            if !enabled {
                return Err("amdvi: IRTE slot not active");
            }
            self.group_irts[group_idx]
                .1
                .write_entry(index, dest_apic_id, vector, req_eoi);
            return self.flush_group_irt(group_idx);
        }
        if let Some(hpet_idx) = self
            .hpet_irts
            .iter()
            .position(|(_, dev_id, _)| *dev_id == source_id)
        {
            let (enabled, req_eoi, _) = self.hpet_irts[hpet_idx]
                .2
                .read_slot(index)
                .ok_or("amdvi: HPET IRTE index out of range")?;
            if !enabled {
                return Err("amdvi: HPET IRTE slot not active");
            }
            self.hpet_irts[hpet_idx]
                .2
                .write_entry(index, dest_apic_id, vector, req_eoi);
            let dev_id = self.hpet_irts[hpet_idx].1;
            return self.submit_and_wait(&[AmdCommand::invalidate_interrupt_table(dev_id)]);
        }
        Err("amdvi: unknown IRTE source_id")
    }

    /// Live-retarget an IOAPIC pin owned by this unit to `dest_apic_id`.
    pub fn set_ioapic_affinity(
        &mut self,
        ioapic_id: u8,
        pin: u8,
        dest_apic_id: u32,
    ) -> Result<bool, &'static str> {
        let Some(&(_, _, index)) = self
            .ioapic_pins
            .iter()
            .find(|&&(id, p, _)| id == ioapic_id && p == pin)
        else {
            return Ok(false);
        };
        if !self.x2apic_mode && dest_apic_id > u32::from(u8::MAX) {
            return Err("amdvi: legacy IOAPIC IRTE destination exceeds 8-bit APIC ID");
        }
        let Some(ioapic_idx) = self
            .ioapic_irts
            .iter()
            .position(|(id, _, _)| *id == ioapic_id)
        else {
            return Ok(false);
        };
        let (enabled, req_eoi, vector) = self.ioapic_irts[ioapic_idx]
            .2
            .read_slot(index)
            .ok_or("amdvi: IOAPIC IRTE index out of range")?;
        if !enabled {
            return Err("amdvi: IOAPIC IRTE not active");
        }
        self.ioapic_irts[ioapic_idx]
            .2
            .write_entry(index, dest_apic_id, vector, req_eoi);
        let dev_id = self.ioapic_irts[ioapic_idx].1;
        self.submit_and_wait(&[AmdCommand::invalidate_interrupt_table(dev_id)])?;
        Ok(true)
    }

    fn push_command(&mut self, cmd: AmdCommand) {
        let base = phys_to_virt(PhysAddr(self.cmd_buf.0)).0 as *mut AmdCommand;
        let slot = unsafe { base.add(self.cmd_tail) };
        unsafe {
            write_volatile(&raw mut (*slot).words[0], cmd.words[0]);
            write_volatile(&raw mut (*slot).words[1], cmd.words[1]);
            write_volatile(&raw mut (*slot).words[2], cmd.words[2]);
            write_volatile(&raw mut (*slot).words[3], cmd.words[3]);
        }
        self.cmd_tail = (self.cmd_tail + 1) % RING_ENTRIES;
    }

    pub fn submit_and_wait(&mut self, commands: &[AmdCommand]) -> Result<(), &'static str> {
        self.completion_seq = self.completion_seq.wrapping_add(1).max(1);
        let expected = self.completion_seq;
        let wait_cmd = AmdCommand::completion_wait(self.completion_page.0, expected);

        for &cmd in commands {
            self.push_command(cmd);
        }
        self.push_command(wait_cmd);

        fence(Ordering::SeqCst);
        write64(
            self.mmio_base,
            reg::CMD_BUF_TAIL,
            (self.cmd_tail * 16) as u64,
        );

        let completion_ptr = phys_to_virt(PhysAddr(self.completion_page.0)).0 as *const u64;
        for _ in 0..MAX_WAIT_ITERS {
            if unsafe { read_volatile(completion_ptr) } == expected {
                return Ok(());
            }
            // Fallback check: some emulators advance HEAD == TAIL even if store is delayed.
            let head = read64(self.mmio_base, reg::CMD_BUF_HEAD) & (RING_BYTES - 1);
            let tail = (self.cmd_tail * 16) as u64;
            if head == tail && unsafe { read_volatile(completion_ptr) } == expected {
                return Ok(());
            }
            cpu::pause();
        }
        Err("amdvi: command completion wait timed out")
    }

    pub fn invalidate_pages(
        &mut self,
        domain_id: u16,
        iova: u64,
        pages: usize,
    ) -> Result<(), &'static str> {
        if pages == PAGES_PER_1G && iova.is_multiple_of(PAGE_1G) {
            return self
                .submit_and_wait(&[AmdCommand::invalidate_pages_sized(domain_id, iova, PAGE_1G)]);
        }
        if pages == PAGES_PER_2M && iova.is_multiple_of(PAGE_2M) {
            return self
                .submit_and_wait(&[AmdCommand::invalidate_pages_sized(domain_id, iova, PAGE_2M)]);
        }
        if pages > 16 {
            return self.submit_and_wait(&[AmdCommand::invalidate_domain_pages(domain_id)]);
        }
        let mut cmds = [AmdCommand::default(); 16];
        for (page, slot) in cmds[..pages].iter_mut().enumerate() {
            *slot = AmdCommand::invalidate_page(domain_id, iova + (page as u64) * 4096);
        }
        self.submit_and_wait(&cmds[..pages])
    }

    /// Clear DMA translation bits (`TV | IR | IW`) on `dev_id`'s DTE while
    /// keeping `V = 1` and `words[2]` (Interrupt Remapping Table) intact so
    /// live hardware never observes a torn DTE pairing `new_domain_id` with
    /// `old_root_phys`.
    fn clear_dte_translation(&mut self, dev_id: u16) -> Result<(), &'static str> {
        let idx = dev_id as usize;
        if idx >= self.dev_table_entries {
            return Err("amdvi: DeviceID exceeds allocated device table");
        }
        let slot = unsafe {
            (phys_to_virt(PhysAddr(self.dev_table.0)).0 as *mut DeviceTableEntry).add(idx)
        };
        unsafe {
            let cur_w0 = read_volatile(&raw const (*slot).words[0]);
            let cleared =
                cur_w0 & !(DeviceTableEntry::TV | DeviceTableEntry::IR | DeviceTableEntry::IW);
            write_volatile(&raw mut (*slot).words[0], cleared);
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    fn invalidate_devtab_entries_chunked(&mut self, rids: &[u16]) -> Result<(), &'static str> {
        let mut cmds = [AmdCommand::default(); 16];
        for chunk in rids.chunks(cmds.len()) {
            for (slot, &rid) in cmds[..chunk.len()].iter_mut().zip(chunk.iter()) {
                *slot = AmdCommand::invalidate_devtab_entry(rid);
            }
            self.submit_and_wait(&cmds[..chunk.len()])?;
        }
        Ok(())
    }

    /// Rebind every Device ID in `rids` from `old_domain_id` to
    /// `(new_domain_id, new_root_phys)`, preserving any existing Interrupt
    /// Remapping Table configuration on each DTE, with zero heap allocations
    /// under the leaf `UnitLock`. Returns the number of ATS Device-TLB
    /// invalidations issued.
    pub fn rebind_device_domain(
        &mut self,
        rids: &[u16],
        ats_rids: &[(u16, u8)],
        old_domain_id: u16,
        new_domain_id: u16,
        new_root_phys: u64,
    ) -> Result<u64, &'static str> {
        // 1. Disable DMA translation on all group RIDs (keeping V=1 and IRT)
        //    and wait for DTE cache invalidation before flushing old domain.
        for &rid in rids {
            self.clear_dte_translation(rid)?;
        }
        self.invalidate_devtab_entries_chunked(rids)?;
        self.submit_and_wait(&[AmdCommand::invalidate_domain_pages(old_domain_id)])?;
        let ats_flushed = if !ats_rids.is_empty() {
            self.invalidate_dev_tlb(ats_rids, 0, usize::MAX)?
        } else {
            0
        };

        // 2. Install new DTEs (preserving per-group IRT) and flush DTE + new domain.
        for &rid in rids {
            let mut dte =
                DeviceTableEntry::translated(new_root_phys, new_domain_id, AmdPageTable::LEVELS);
            if ats_rids.iter().any(|&(r, _)| r == rid) {
                dte = dte.with_iotlb();
            }
            if let Some((_, irt)) = self
                .group_irts
                .iter()
                .find(|(group_rids, _)| group_rids.contains(&rid))
            {
                dte = dte.with_interrupt_table(irt.phys(), irt.len_power());
            }
            self.set_dte(rid, dte)?;
        }
        self.invalidate_devtab_entries_chunked(rids)?;
        self.submit_and_wait(&[AmdCommand::invalidate_domain_pages(new_domain_id)])?;
        Ok(ats_flushed)
    }

    /// Issue `INVALIDATE_IOTLB_PAGES` (Device-TLB / PCIe ATS) commands for every
    /// `(device_id, max_pend)` endpoint in `ats_rids`. Stack-allocated (zero heap).
    pub fn invalidate_dev_tlb(
        &mut self,
        ats_rids: &[(u16, u8)],
        iova: u64,
        pages: usize,
    ) -> Result<u64, &'static str> {
        if ats_rids.is_empty() || !self.iotlb_supported() {
            return Ok(0);
        }
        let mut issued = 0u64;
        for &(rid, max_pend) in ats_rids {
            if pages == PAGES_PER_1G && iova.is_multiple_of(PAGE_1G) {
                self.submit_and_wait(&[AmdCommand::invalidate_iotlb_sized(
                    rid, max_pend, iova, PAGE_1G,
                )])?;
                issued += 1;
            } else if pages == PAGES_PER_2M && iova.is_multiple_of(PAGE_2M) {
                self.submit_and_wait(&[AmdCommand::invalidate_iotlb_sized(
                    rid, max_pend, iova, PAGE_2M,
                )])?;
                issued += 1;
            } else if pages > 16 {
                self.submit_and_wait(&[AmdCommand::invalidate_iotlb_all(rid, max_pend)])?;
                issued += 1;
            } else {
                let mut cmds = [AmdCommand::default(); 16];
                for (page, slot) in cmds[..pages].iter_mut().enumerate() {
                    *slot = AmdCommand::invalidate_iotlb_page(
                        rid,
                        max_pend,
                        iova + (page as u64) * 4096,
                    );
                }
                self.submit_and_wait(&cmds[..pages])?;
                issued += pages as u64;
            }
        }
        Ok(issued)
    }
}

const EVENT_DRAIN_BATCH: usize = 32;

fn drain_unit_events(
    unit: EventUnitInfo,
    out: &mut [Option<FaultEvent>; EVENT_DRAIN_BATCH],
    len: &mut usize,
) {
    let mut head = read64(unit.mmio_base, reg::EVT_LOG_HEAD) & (RING_BYTES - 1);
    let tail = read64(unit.mmio_base, reg::EVT_LOG_TAIL) & (RING_BYTES - 1);

    let mut processed = 0;
    while head != tail && processed < RING_ENTRIES && *len < EVENT_DRAIN_BATCH {
        let entry_ptr = (unit.event_log_virt + head) as *const u32;
        let words = unsafe {
            [
                read_volatile(entry_ptr),
                read_volatile(entry_ptr.add(1)),
                read_volatile(entry_ptr.add(2)),
                read_volatile(entry_ptr.add(3)),
            ]
        };
        let event = match AmdEvent::decode(words) {
            AmdEvent::IoPageFault {
                device_id,
                address,
                is_write,
                present,
                ..
            } => FaultEvent {
                unit: unit.unit_index,
                segment: unit.segment,
                source_id: device_id,
                address,
                is_write,
                device_scoped: true,
                reason: AmdEvent::CODE_IO_PAGE_FAULT,
                reason_str: if present {
                    if is_write {
                        "I/O page write permission fault"
                    } else {
                        "I/O page read permission fault"
                    }
                } else {
                    "I/O page not present"
                },
            },
            AmdEvent::Other {
                code,
                device_id,
                address,
            } => FaultEvent {
                unit: unit.unit_index,
                segment: unit.segment,
                source_id: device_id,
                address,
                is_write: false,
                device_scoped: AmdEvent::is_device_scoped(code),
                reason: code,
                reason_str: AmdEvent::code_str(code),
            },
        };
        out[*len] = Some(event);
        *len += 1;
        head = (head + 16) % RING_BYTES;
        processed += 1;
    }

    if processed > 0 {
        write64(unit.mmio_base, reg::EVT_LOG_HEAD, head);
    }
    let st = read64(unit.mmio_base, reg::STATUS);
    let clear = st & (status::EVENT_OVERFLOW | status::EVENT_LOG_INT);
    if clear != 0 {
        write64(unit.mmio_base, reg::STATUS, clear);
    }
}

fn amdvi_event_irq(_vector: u8) {
    poll_faults();
}

/// Drain pending events across all registered AMD-Vi units, releasing
/// `EVENT_UNITS` before recording faults or waking `IO_WAIT`.
pub fn poll_faults() {
    let mut batch = [None; EVENT_DRAIN_BATCH];
    let mut len = 0usize;
    {
        let units = EVENT_UNITS.lock();
        for slot in 0..units.count {
            if let Some(info) = units.units[slot] {
                drain_unit_events(info, &mut batch, &mut len);
            }
        }
    }
    let mut wake_vfio = false;
    for event in batch[..len].iter().flatten() {
        if record_fault(*event) {
            wake_vfio = true;
        }
    }
    if wake_vfio {
        crate::scheduler::wake_io();
    }
}

/// Top-level AMD-Vi backend owning all IVHD units and IVMD metadata.
pub struct AmdViBackend {
    pub units: Vec<AmdViUnit>,
    pub ivmds: Vec<Ivmd>,
}

/// Per-group table setup returned by [`AmdViBackend::init`]:
/// `(group_id, unit_index, pt, ats_rids)` where `ats_rids` lists `(rid, max_pend)`
/// pairs for PCIe ATS-enabled endpoints in this group.
pub type AmdGroupTable = (u16, usize, Option<AmdPageTable>, Vec<(u16, u8)>);

impl AmdViBackend {
    pub fn init(
        table: &IvrsTable,
        devices: &[PciDevice],
        groups: &[IommuGroup],
        mode: IommuMode,
        intremap_requested: bool,
        x2apic_requested: bool,
        ats_requested: bool,
    ) -> Result<(Self, Vec<AmdGroupTable>), &'static str> {
        if table.ivhds.is_empty() {
            return Err("amdvi: IVRS has no IVHD units");
        }

        let mut units = Vec::with_capacity(table.ivhds.len());
        for (idx, ivhd) in table.ivhds.iter().enumerate() {
            let unit = AmdViUnit::new(idx as u8, ivhd, devices)?;
            units.push(unit);
        }

        // Real AMD-Vi platforms and QEMU `intremap=on` advertise the IOAPIC via
        // an IVHD Special (`0x48`, variety=1) entry; QEMU `intremap=off` omits
        // it and rejects DTEs with `IV = 1`, so require at least one Special
        // IOAPIC entry before enabling Interrupt Remapping.
        let has_ioapic_special = units.iter().any(|u| {
            u.ivhd.entries.iter().any(|entry| {
                matches!(
                    entry,
                    IvhdDeviceEntry::Special {
                        variety: IVHD_SPECIAL_IOAPIC,
                        ..
                    }
                )
            })
        });
        let enable_ir = intremap_requested
            && has_ioapic_special
            && interrupt_controller::msi_destination().is_some();
        let enable_x2apic = enable_ir
            && x2apic_requested
            && interrupt_controller::x2apic_supported()
            && units.iter().all(|u| u.efr_supports_x2apic());

        let ivmds = table.ivmds.clone();
        let mut group_tables: Vec<AmdGroupTable> = Vec::with_capacity(groups.len());
        let mut ats_to_enable: Vec<Address> = Vec::new();

        let mut unit_rids: Vec<Vec<u16>> = (0..units.len()).map(|_| Vec::new()).collect();
        let mut unit_ir_rids: Vec<Vec<u16>> = (0..units.len()).map(|_| Vec::new()).collect();

        // Pre-populate DTEs for every group before enabling IOMMU.
        for group in groups {
            // Leave the IOMMU's own PCI device(s) in passthrough without IR so
            // its own event MSI and config space stay unaffected.
            let is_iommu_dev = units.iter().any(|u| {
                u.ivhd.segment == group.segment && group.requester_ids.contains(&u.ivhd.device_id)
            });
            let Some(unit_idx) =
                Self::find_unit_for_rids(&units, group.segment, &group.requester_ids)
            else {
                continue;
            };
            let domain_id = group.id;
            let unit_ats_ok = ats_requested && units[unit_idx].iotlb_supported();

            let attach_irt = |unit: &mut AmdViUnit,
                              ir_rids: &mut Vec<u16>,
                              dte: DeviceTableEntry|
             -> Result<DeviceTableEntry, &'static str> {
                if enable_ir && !is_iommu_dev {
                    let irt =
                        AmdIrt::new(enable_x2apic).ok_or("amdvi: out of memory for PCI IRT")?;
                    let dte = dte.with_interrupt_table(irt.phys(), irt.len_power());
                    unit.group_irts.push((group.requester_ids.clone(), irt));
                    for &rid in &group.requester_ids {
                        if !ir_rids.contains(&rid) {
                            ir_rids.push(rid);
                        }
                    }
                    Ok(dte)
                } else {
                    Ok(dte)
                }
            };

            if is_iommu_dev {
                for &member in &group.members {
                    pci::claim_kernel_device(member, "amd-vi");
                }
            }
            if is_iommu_dev || mode == IommuMode::Passthrough {
                let dte = attach_irt(
                    &mut units[unit_idx],
                    &mut unit_ir_rids[unit_idx],
                    DeviceTableEntry::passthrough(domain_id),
                )?;
                for &rid in &group.requester_ids {
                    units[unit_idx].set_dte(rid, dte)?;
                    unit_rids[unit_idx].push(rid);
                }
                group_tables.push((group.id, unit_idx, None, Vec::new()));
            } else if mode == IommuMode::Strict {
                let mut pt =
                    AmdPageTable::new().ok_or("amdvi: out of memory for I/O page table")?;
                // Identity-map any IVMD unity regions applicable to this group.
                for ivmd in &ivmds {
                    if ivmd.is_unity()
                        && !ivmd.is_exclusion()
                        && group.requester_ids.iter().any(|&rid| ivmd.applies_to(rid))
                    {
                        let start = ivmd.start_address & !0xfff;
                        let end = ivmd
                            .start_address
                            .saturating_add(ivmd.memory_length)
                            .checked_next_multiple_of(4096)
                            .unwrap_or(start);
                        let pages = ((end.saturating_sub(start)) / 4096) as usize;
                        if pages > 0 {
                            pt.map_pages(
                                start,
                                start,
                                pages,
                                DmaAccess {
                                    read: ivmd.readable(),
                                    write: ivmd.writable(),
                                },
                                true,
                                true,
                            )?;
                        }
                    }
                }
                let mut ats_rids: Vec<(u16, u8)> = Vec::new();
                if unit_ats_ok {
                    for &member in &group.members {
                        if let Some(cap) = pci::ats_capability(member) {
                            let rid = member.requester_id();
                            if !ats_rids.iter().any(|&(r, _)| r == rid) {
                                ats_rids.push((rid, cap.max_invs_pend()));
                            }
                            ats_to_enable.push(member);
                        }
                    }
                }
                let dte_plain = attach_irt(
                    &mut units[unit_idx],
                    &mut unit_ir_rids[unit_idx],
                    DeviceTableEntry::translated(pt.root_phys(), domain_id, AmdPageTable::LEVELS),
                )?;
                let dte_ats = dte_plain.with_iotlb();
                for &rid in &group.requester_ids {
                    let dte = if ats_rids.iter().any(|&(r, _)| r == rid) {
                        dte_ats
                    } else {
                        dte_plain
                    };
                    units[unit_idx].set_dte(rid, dte)?;
                    unit_rids[unit_idx].push(rid);
                }
                group_tables.push((group.id, unit_idx, Some(pt), ats_rids));
            }
        }

        // Program IOAPIC and MSI-capable HPET IRTs & DTEs when Interrupt Remapping is enabled.
        if enable_ir {
            for (idx, unit) in units.iter_mut().enumerate() {
                unit.setup_ioapic_ir(enable_x2apic, &mut unit_rids[idx])?;
                for &(_, ioapic_dev_id, _) in &unit.ioapic_irts {
                    if !unit_ir_rids[idx].contains(&ioapic_dev_id) {
                        unit_ir_rids[idx].push(ioapic_dev_id);
                    }
                }
                unit.setup_hpet_ir(enable_x2apic, &mut unit_rids[idx])?;
                for &(_, hpet_dev_id, _) in &unit.hpet_irts {
                    if !unit_ir_rids[idx].contains(&hpet_dev_id) {
                        unit_ir_rids[idx].push(hpet_dev_id);
                    }
                }
                unit.ir_enabled = true;
                unit.x2apic_mode = enable_x2apic;
            }
        }

        // Enable every unit, invalidate all caches + every programmed DTE & IRT.
        for ((unit, rids), ir_rids) in units
            .iter_mut()
            .zip(unit_rids.iter())
            .zip(unit_ir_rids.iter())
        {
            unit.enable(devices, rids, ir_rids)?;
        }

        // Enable PCIe ATS on endpoints AFTER IOMMU_EN = 1 and DTEs are live.
        for addr in ats_to_enable {
            if pci::enable_ats(addr).is_some() {
                crate::kinfo!("iommu: amdvi PCIe ATS enabled on {}", addr);
            } else {
                crate::kwarn!("iommu: amdvi failed to enable PCIe ATS on {}", addr);
            }
        }

        // Transition Local APIC into x2APIC MSR mode AFTER GAEn=1 & XTEn=1 are live.
        if enable_x2apic
            && units.iter().all(|u| u.x2apic_mode)
            && let Err(error) = interrupt_controller::enable_x2apic()
        {
            crate::kwarn!("iommu: amdvi x2APIC handoff failed: {}", error);
        }

        Ok((Self { units, ivmds }, group_tables))
    }

    pub fn ir_enabled(&self) -> bool {
        self.units.iter().any(|u| u.ir_enabled)
    }

    pub fn x2apic_enabled(&self) -> bool {
        self.units.iter().any(|u| u.x2apic_mode) && interrupt_controller::x2apic_enabled()
    }

    pub fn hpet_count(&self) -> usize {
        self.units.iter().map(|u| u.hpet_irts.len()).sum()
    }

    fn find_unit_for_rids(units: &[AmdViUnit], segment: u16, rids: &[u16]) -> Option<usize> {
        for (idx, unit) in units.iter().enumerate() {
            if unit.ivhd.segment == segment && rids.iter().any(|&rid| unit.ivhd.covers(rid)) {
                return Some(idx);
            }
        }
        // Fallback to the first unit in the same PCI segment if firmware omitted
        // explicit device ranges.
        units.iter().position(|u| u.ivhd.segment == segment)
    }

    pub fn ivmd_ranges_for(&self, rids: &[u16]) -> Vec<(u64, u64)> {
        let mut ranges = Vec::new();
        for ivmd in &self.ivmds {
            if rids.iter().any(|&rid| ivmd.applies_to(rid)) && ivmd.memory_length > 0 {
                ranges.push((
                    ivmd.start_address,
                    ivmd.start_address.saturating_add(ivmd.memory_length),
                ));
            }
        }
        ranges
    }
}
