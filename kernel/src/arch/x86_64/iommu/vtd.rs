//! Intel VT-d (`DMAR`) hardware DMA Remapping backend.

use super::dmar::{
    DmarTable, Drhd, Rmrr, SCOPE_IOAPIC, SCOPE_MSI_CAPABLE_HPET, SCOPE_PCI_ENDPOINT,
    SCOPE_PCI_SUB_HIERARCHY, resolve_scope_sid,
};
use super::group::IommuGroup;
use super::vtd_tables::{
    AddressWidth, ContextEntry, QiDescriptor, RootEntry, SlptEntry, VtdCaps, VtdFaultRecord,
    VtdIrte, ccmd, fault, gcmd, iotlb, iqa_reg, irta_reg, pmen, reg, remappable_ioapic_rte,
    remappable_msi_address,
};
use super::{DmaAccess, FaultEvent, IommuMode, IrHandle, RemappedMsi, record_fault};
use crate::arch::x86_64::{cpu, interrupt_controller, vectors};
use crate::drivers::pci::{config::Address, device::PciDevice, msi};
use crate::mm::frame::{self, AllocationConstraints, AllocationOrder, PhysAddr, PhysFrame};
use crate::mm::paging::{map_mmio, phys_to_virt};
use crate::sync::IrqSpinMutex;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

const MAX_WAIT_ITERS: usize = 1_000_000;
const MAX_FAULT_UNITS: usize = 8;
const PAGE_2M: u64 = 2 * 1024 * 1024;
const PAGES_PER_2M: usize = 512;
const PAGE_1G: u64 = 1024 * 1024 * 1024;
const PAGES_PER_1G: usize = 262_144;
/// 4 KiB Invalidation Queue = 256 × 16-byte descriptors (`QS = 0`).
const QI_RING_ENTRIES: usize = 256;
/// 4 KiB Interrupt Remapping Table = 256 × 16-byte IRTEs (`S = 7`).
const IRTA_SIZE_ORDER: u8 = 7;
const IRTE_COUNT: usize = 256;

#[derive(Clone, Copy)]
struct FaultUnitInfo {
    mmio_base: u64,
    fro: u64,
    nfr: usize,
    unit_index: u8,
    segment: u16,
}

struct FaultUnits {
    units: [Option<FaultUnitInfo>; MAX_FAULT_UNITS],
    count: usize,
}

impl FaultUnits {
    const fn new() -> Self {
        Self {
            units: [None; MAX_FAULT_UNITS],
            count: 0,
        }
    }
}

/// Separate from the main IOMMU lock so fault IRQs can drain FRCD registers
/// without ever contending with DMA map/unmap operations.
static FAULT_UNITS: IrqSpinMutex<FaultUnits> = IrqSpinMutex::new(FaultUnits::new());

fn alloc_zeroed_page() -> Option<PhysFrame> {
    let frame =
        frame::alloc_contiguous_in_range(AllocationOrder::ZERO, AllocationConstraints::default())
            .ok()?;
    let ptr = phys_to_virt(PhysAddr(frame.0)).0 as *mut u8;
    unsafe { core::ptr::write_bytes(ptr, 0, 4096) };
    Some(frame)
}

#[inline]
fn read32(base: u64, offset: u64) -> u32 {
    unsafe { read_volatile((base + offset) as *const u32) }
}

#[inline]
fn write32(base: u64, offset: u64, value: u32) {
    unsafe { write_volatile((base + offset) as *mut u32, value) }
}

#[inline]
fn read64(base: u64, offset: u64) -> u64 {
    unsafe { read_volatile((base + offset) as *const u64) }
}

#[inline]
fn write64(base: u64, offset: u64, value: u64) {
    unsafe { write_volatile((base + offset) as *mut u64, value) }
}

fn flush_if_needed(coherent: bool, virt: usize, len: usize) {
    if !coherent {
        unsafe { cpu::clflush_range(virt, len) };
    }
}

/// One VT-d Second-Level Page Table (3-level 39-bit or 4-level 48-bit).
pub struct Slpt {
    root: PhysFrame,
    aw: AddressWidth,
    coherent: bool,
    snoop: bool,
    mapped_pages: usize,
    mapped_2m_pages: usize,
    mapped_1g_pages: usize,
}

impl Slpt {
    pub fn new(aw: AddressWidth, coherent: bool, snoop: bool) -> Option<Self> {
        let root = alloc_zeroed_page()?;
        flush_if_needed(coherent, phys_to_virt(PhysAddr(root.0)).0 as usize, 4096);
        Some(Self {
            root,
            aw,
            coherent,
            snoop,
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

    /// Recursively collect every page-table frame owned by this SLPT (including
    /// its root) for release outside all IOMMU locks.
    pub fn destroy(self) -> Vec<PhysFrame> {
        fn walk(table_phys: u64, level: usize, out: &mut Vec<PhysFrame>) {
            if level > 0 {
                let entries = Slpt::table_ptr(table_phys);
                for idx in 0..512 {
                    let entry = unsafe { read_volatile(entries.add(idx)) };
                    if entry.is_present() && !entry.is_superpage() {
                        walk(entry.phys(), level - 1, out);
                    }
                }
            }
            out.push(PhysFrame(table_phys));
        }
        let mut freed = Vec::new();
        walk(self.root.0, self.aw.levels() - 1, &mut freed);
        freed
    }

    fn table_ptr(frame_phys: u64) -> *mut SlptEntry {
        phys_to_virt(PhysAddr(frame_phys)).0 as *mut SlptEntry
    }

    fn level_index(iova: u64, level: usize) -> usize {
        ((iova >> (12 + level * 9)) & 0x1ff) as usize
    }

    fn ensure_dir_child(&self, table_phys: u64, idx: usize) -> Result<u64, &'static str> {
        let slot = unsafe { Self::table_ptr(table_phys).add(idx) };
        let entry = unsafe { read_volatile(slot) };
        if entry.is_present() {
            Ok(entry.phys())
        } else {
            let child = alloc_zeroed_page().ok_or("vtd: out of memory for SLPT")?;
            flush_if_needed(
                self.coherent,
                phys_to_virt(PhysAddr(child.0)).0 as usize,
                4096,
            );
            let dir = SlptEntry::directory(child.0);
            unsafe { write_volatile(slot, dir) };
            flush_if_needed(self.coherent, slot as usize, 8);
            Ok(child.0)
        }
    }

    /// Map `pages` contiguous 4 KiB pages starting at `iova` -> `phys`,
    /// automatically promoting 1 GiB-aligned spans (`allow_1g`) to Level-2
    /// superpages and 2 MiB-aligned spans (`allow_2m`) to Level-1 superpages.
    pub fn map_pages(
        &mut self,
        iova: u64,
        phys: u64,
        pages: usize,
        access: DmaAccess,
        allow_1g: bool,
        allow_2m: bool,
    ) -> Result<(), &'static str> {
        let top_level = self.aw.levels() - 1;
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
                    table_phys = match self.ensure_dir_child(table_phys, idx) {
                        Ok(next) => next,
                        Err(err) => {
                            if done > 0 {
                                // Clear partial leaf PTEs without freeing intermediate
                                // directory frames (avoids paging-structure cache UAF
                                // before an IOTLB flush).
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
                    let leaf = SlptEntry::leaf_1g(cur_phys, access.read, access.write, self.snoop);
                    unsafe { write_volatile(slot, leaf) };
                    flush_if_needed(self.coherent, slot as usize, 8);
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
                    table_phys = match self.ensure_dir_child(table_phys, idx) {
                        Ok(next) => next,
                        Err(err) => {
                            if done > 0 {
                                // Clear partial leaf PTEs without freeing intermediate
                                // directory frames (avoids paging-structure cache UAF
                                // before an IOTLB flush).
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
                    let leaf = SlptEntry::leaf_2m(cur_phys, access.read, access.write, self.snoop);
                    unsafe { write_volatile(slot, leaf) };
                    flush_if_needed(self.coherent, slot as usize, 8);
                    self.mapped_2m_pages += 1;
                    self.mapped_pages += PAGES_PER_2M;
                    done += PAGES_PER_2M;
                    continue;
                }
            }

            let mut table_phys = self.root.0;
            for level in (1..=top_level).rev() {
                let idx = Self::level_index(cur_iova, level);
                table_phys = match self.ensure_dir_child(table_phys, idx) {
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
            let leaf = SlptEntry::leaf(cur_phys, access.read, access.write, self.snoop);
            unsafe { write_volatile(slot, leaf) };
            flush_if_needed(self.coherent, slot as usize, 8);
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
        let top_level = self.aw.levels() - 1;
        for (index, &frame) in frames.iter().enumerate() {
            let cur_iova = iova + (index as u64) * 4096;
            let mut table_phys = self.root.0;
            for level in (1..=top_level).rev() {
                let idx = Self::level_index(cur_iova, level);
                table_phys = match self.ensure_dir_child(table_phys, idx) {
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
            let leaf = SlptEntry::leaf(frame.0, access.read, access.write, self.snoop);
            unsafe { write_volatile(slot, leaf) };
            flush_if_needed(self.coherent, slot as usize, 8);
            if !prev.is_present() {
                self.mapped_pages += 1;
            }
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    /// Unmap `pages` 4 KiB pages starting at `iova` (handling 1 GiB, 2 MiB, and
    /// 4 KiB leaves), pruning any now-empty intermediate page tables. Returns
    /// freed page-table frames to release **after** IOTLB invalidation completes.
    pub fn unmap_pages(&mut self, iova: u64, pages: usize) -> Vec<PhysFrame> {
        self.unmap_pages_inner(iova, pages, true)
    }

    fn unmap_pages_inner(&mut self, iova: u64, pages: usize, prune: bool) -> Vec<PhysFrame> {
        let top_level = self.aw.levels() - 1;
        let mut freed_tables = Vec::new();
        let mut done = 0usize;

        while done < pages {
            let cur_iova = iova + (done as u64) * 4096;
            let mut path = [(0u64, 0usize); 4];
            let mut table_phys = self.root.0;
            let mut reached = true;
            let mut super_level: Option<usize> = None;

            for level in (1..=top_level).rev() {
                let idx = Self::level_index(cur_iova, level);
                path[level] = (table_phys, idx);
                let entry = unsafe { read_volatile(Self::table_ptr(table_phys).add(idx)) };
                if !entry.is_present() {
                    reached = false;
                    break;
                }
                if (level == 2 || level == 1) && entry.is_superpage() {
                    super_level = Some(level);
                    break;
                }
                table_phys = entry.phys();
            }

            if !reached {
                done += 1;
                continue;
            }

            let prune_start = match super_level {
                Some(2) => {
                    let (pdpt_phys, pdpt_idx) = path[2];
                    let pdpt_slot = unsafe { Self::table_ptr(pdpt_phys).add(pdpt_idx) };
                    unsafe { write_volatile(pdpt_slot, SlptEntry::EMPTY) };
                    flush_if_needed(self.coherent, pdpt_slot as usize, 8);
                    self.mapped_1g_pages = self.mapped_1g_pages.saturating_sub(1);
                    self.mapped_pages = self.mapped_pages.saturating_sub(PAGES_PER_1G);
                    done += PAGES_PER_1G.min(pages - done);
                    2
                }
                Some(1) => {
                    let (pd_phys, pd_idx) = path[1];
                    let pd_slot = unsafe { Self::table_ptr(pd_phys).add(pd_idx) };
                    unsafe { write_volatile(pd_slot, SlptEntry::EMPTY) };
                    flush_if_needed(self.coherent, pd_slot as usize, 8);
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
                        unsafe { write_volatile(leaf_slot, SlptEntry::EMPTY) };
                        flush_if_needed(self.coherent, leaf_slot as usize, 8);
                        self.mapped_pages = self.mapped_pages.saturating_sub(1);
                    }
                    done += 1;
                    0
                }
            };

            // Prune empty non-root page tables upward (skipped on OOM rollback
            // so intermediate frames are never freed before an IOTLB flush).
            if prune {
                for level in prune_start..top_level {
                    let child_phys = path[level].0;
                    if !Self::table_is_empty(child_phys) {
                        break;
                    }
                    let (parent_phys, parent_idx) = path[level + 1];
                    let parent_slot = unsafe { Self::table_ptr(parent_phys).add(parent_idx) };
                    unsafe { write_volatile(parent_slot, SlptEntry::EMPTY) };
                    flush_if_needed(self.coherent, parent_slot as usize, 8);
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

/// Hardware Queued Invalidation ring (`IQA`/`IQH`/`IQT`) owned by a `VtdUnit`.
struct InvalidationQueue {
    ring: PhysFrame,
    tail: usize,
    wait_page: PhysFrame,
    seq: u32,
}

/// Hardware Interrupt Remapping Table (`IRTA`, 256 IRTEs) owned by a `VtdUnit`.
struct InterruptRemapTable {
    table: PhysFrame,
    /// Allocation bitmap for `0..256` IRTE handles (`1` = allocated).
    used: [u64; 4],
    allocated: usize,
}

impl InterruptRemapTable {
    fn new(coherent: bool) -> Option<Self> {
        let table = alloc_zeroed_page()?;
        flush_if_needed(coherent, phys_to_virt(PhysAddr(table.0)).0 as usize, 4096);
        Some(Self {
            table,
            used: [0; 4],
            allocated: 0,
        })
    }

    fn alloc_slot(&mut self) -> Option<u16> {
        for (word_idx, word) in self.used.iter_mut().enumerate() {
            if *word != u64::MAX {
                let bit = (!*word).trailing_zeros() as usize;
                let handle = word_idx * 64 + bit;
                if handle < IRTE_COUNT {
                    *word |= 1u64 << bit;
                    self.allocated += 1;
                    return Some(handle as u16);
                }
            }
        }
        None
    }

    fn free_slot(&mut self, handle: u16) {
        let idx = handle as usize;
        if idx < IRTE_COUNT {
            let mask = 1u64 << (idx % 64);
            if self.used[idx / 64] & mask != 0 {
                self.used[idx / 64] &= !mask;
                self.allocated = self.allocated.saturating_sub(1);
            }
        }
    }

    fn read_entry(&self, handle: u16) -> Option<VtdIrte> {
        if (handle as usize) >= IRTE_COUNT {
            return None;
        }
        let slot = unsafe {
            (phys_to_virt(PhysAddr(self.table.0)).0 as *const VtdIrte).add(handle as usize)
        };
        Some(unsafe {
            VtdIrte {
                low: read_volatile(&raw const (*slot).low),
                high: read_volatile(&raw const (*slot).high),
            }
        })
    }

    fn write_entry(&self, handle: u16, entry: VtdIrte, coherent: bool) {
        let slot = unsafe {
            (phys_to_virt(PhysAddr(self.table.0)).0 as *mut VtdIrte).add(handle as usize)
        };
        unsafe {
            // Write high (SID/SVT) before low (Present bit).
            write_volatile(&raw mut (*slot).high, entry.high);
            fence(Ordering::SeqCst);
            write_volatile(&raw mut (*slot).low, entry.low);
        }
        flush_if_needed(coherent, slot as usize, 16);
        fence(Ordering::SeqCst);
    }

    /// Atomically update only the 64-bit `low` half (vector + destination) of
    /// a present IRTE without disturbing `high` (`SID`/`SVT`).
    fn write_low(&self, handle: u16, low: u64, coherent: bool) {
        let slot = unsafe {
            (phys_to_virt(PhysAddr(self.table.0)).0 as *mut VtdIrte).add(handle as usize)
        };
        unsafe {
            write_volatile(&raw mut (*slot).low, low);
        }
        flush_if_needed(coherent, slot as usize, 16);
        fence(Ordering::SeqCst);
    }
}

/// One Intel VT-d DMA Remapping Hardware Unit (`DRHD`).
pub struct VtdUnit {
    pub index: u8,
    pub register_base: u64,
    pub mmio_base: u64,
    pub segment: u16,
    pub include_pci_all: bool,
    pub explicit_bdfs: Vec<u16>,
    /// `(ioapic_madt_id, resolved_source_id)` from `DMAR` `SCOPE_IOAPIC` entries.
    pub ioapic_sids: Vec<(u8, u16)>,
    /// `(hpet_number, resolved_source_id)` from `DMAR` `SCOPE_MSI_CAPABLE_HPET` entries.
    pub hpet_sids: Vec<(u8, u16)>,
    /// `(ioapic_id, pin, irte_handle)` installed during `enable_ir` for live retargeting.
    ioapic_handles: Vec<(u8, u8, u16)>,
    pub caps: VtdCaps,
    pub aw: AddressWidth,
    root_table: PhysFrame,
    /// Allocated 4 KiB Context Tables, indexed by PCI bus number (`0..256`).
    context_tables: [Option<PhysFrame>; 256],
    qi: Option<InvalidationQueue>,
    ir: Option<InterruptRemapTable>,
    x2apic_mode: bool,
    pub fault_vector: Option<u8>,
}

impl VtdUnit {
    fn new(index: u8, drhd: &Drhd, devices: &[PciDevice]) -> Result<Self, &'static str> {
        // First map one 4 KiB page to read CAP/ECAP and find FRO/IRO offsets.
        let initial_mmio = map_mmio(PhysAddr(drhd.register_base), 0x1000)?;
        let cap = read64(initial_mmio.0, reg::CAP);
        let ecap = read64(initial_mmio.0, reg::ECAP);
        let caps = VtdCaps::new(cap, ecap);

        // Ensure the entire register aperture (including FRCD & IOTLB) is mapped.
        let fault_end = caps.fault_reg_offset() + (caps.num_fault_regs() as u64) * 16;
        let iotlb_end = caps.iotlb_reg_offset() + 16;
        let required_size = 0x1000u64.max(fault_end).max(iotlb_end);
        let mmio_base = if required_size > 0x1000 {
            map_mmio(PhysAddr(drhd.register_base), required_size)?.0
        } else {
            initial_mmio.0
        };

        let aw = if caps.supports_48bit() {
            AddressWidth::Bits48
        } else if caps.supports_39bit() {
            AddressWidth::Bits39
        } else {
            return Err("vtd: unit supports neither 39-bit nor 48-bit SAGAW");
        };

        let root_table = alloc_zeroed_page().ok_or("vtd: out of memory for root table")?;
        flush_if_needed(
            caps.coherent(),
            phys_to_virt(PhysAddr(root_table.0)).0 as usize,
            4096,
        );

        let explicit_bdfs = resolve_scopes(&drhd.scopes, drhd.segment, devices);
        let ioapic_sids = resolve_special_scopes(&drhd.scopes, drhd.segment, SCOPE_IOAPIC, devices);
        let hpet_sids =
            resolve_special_scopes(&drhd.scopes, drhd.segment, SCOPE_MSI_CAPABLE_HPET, devices);

        Ok(Self {
            index,
            register_base: drhd.register_base,
            mmio_base,
            segment: drhd.segment,
            include_pci_all: drhd.include_pci_all(),
            explicit_bdfs,
            ioapic_sids,
            hpet_sids,
            ioapic_handles: Vec::new(),
            caps,
            aw,
            root_table,
            context_tables: [None; 256],
            qi: None,
            ir: None,
            x2apic_mode: false,
            fault_vector: None,
        })
    }

    pub fn qi_enabled(&self) -> bool {
        self.qi.is_some()
    }

    pub fn ir_enabled(&self) -> bool {
        self.ir.is_some()
    }

    pub fn x2apic_enabled(&self) -> bool {
        self.x2apic_mode
    }

    pub fn irte_count(&self) -> usize {
        self.ir.as_ref().map_or(0, |ir| ir.allocated)
    }

    pub fn aw(&self) -> AddressWidth {
        self.aw
    }

    pub fn coherent(&self) -> bool {
        self.caps.coherent()
    }

    pub fn snoop(&self) -> bool {
        self.caps.snoop_control()
    }

    pub fn max_domain_id(&self) -> u16 {
        self.caps
            .max_domains()
            .saturating_sub(1)
            .min(u32::from(u16::MAX)) as u16
    }

    fn flush_write_buffers(&self) {
        if !self.caps.rwbf() {
            return;
        }
        let gsts = read32(self.mmio_base, reg::GSTS) & gcmd::PRESERVE_MASK;
        write32(self.mmio_base, reg::GCMD, gsts | gcmd::WBF);
        for _ in 0..MAX_WAIT_ITERS {
            if read32(self.mmio_base, reg::GSTS) & gcmd::WBF == 0 {
                return;
            }
            cpu::pause();
        }
    }

    fn wait_gsts(&self, mask: u32, expected: u32) -> Result<(), &'static str> {
        for _ in 0..MAX_WAIT_ITERS {
            if (read32(self.mmio_base, reg::GSTS) & mask) == expected {
                return Ok(());
            }
            cpu::pause();
        }
        Err("vtd: GSTS transition timed out")
    }

    fn disable_if_enabled(&self) -> Result<(), &'static str> {
        // Disable Protected Memory if firmware left it on.
        if read32(self.mmio_base, reg::PMEN) & pmen::EPM != 0 {
            write32(self.mmio_base, reg::PMEN, 0);
            for _ in 0..MAX_WAIT_ITERS {
                if read32(self.mmio_base, reg::PMEN) & pmen::PRS == 0 {
                    break;
                }
                cpu::pause();
            }
        }
        let gsts = read32(self.mmio_base, reg::GSTS);
        if gsts & gcmd::IRE != 0 {
            let cmd = (gsts & gcmd::PRESERVE_MASK) & !gcmd::IRE;
            write32(self.mmio_base, reg::GCMD, cmd);
            self.wait_gsts(gcmd::IRE, 0)?;
        }
        let gsts = read32(self.mmio_base, reg::GSTS);
        if gsts & gcmd::QIE != 0 {
            let cmd = (gsts & gcmd::PRESERVE_MASK) & !gcmd::QIE;
            write32(self.mmio_base, reg::GCMD, cmd);
            self.wait_gsts(gcmd::QIE, 0)?;
        }
        let gsts = read32(self.mmio_base, reg::GSTS);
        if gsts & gcmd::TE != 0 {
            let cmd = (gsts & gcmd::PRESERVE_MASK) & !gcmd::TE;
            write32(self.mmio_base, reg::GCMD, cmd);
            self.wait_gsts(gcmd::TE, 0)?;
        }
        Ok(())
    }

    fn enable_qi(&mut self) -> Result<(), &'static str> {
        if !self.caps.qi() {
            return Ok(());
        }
        let ring = alloc_zeroed_page().ok_or("vtd: out of memory for QI ring")?;
        let wait_page = alloc_zeroed_page().ok_or("vtd: out of memory for QI wait page")?;
        flush_if_needed(
            self.caps.coherent(),
            phys_to_virt(PhysAddr(ring.0)).0 as usize,
            4096,
        );
        write64(self.mmio_base, reg::IQT, 0);
        write64(self.mmio_base, reg::IQA, iqa_reg(ring.0, 0));

        let gsts = read32(self.mmio_base, reg::GSTS) & gcmd::PRESERVE_MASK;
        write32(self.mmio_base, reg::GCMD, gsts | gcmd::QIE);
        self.wait_gsts(gcmd::QIE, gcmd::QIE)?;

        self.qi = Some(InvalidationQueue {
            ring,
            tail: 0,
            wait_page,
            seq: 0,
        });
        Ok(())
    }

    fn submit_qi(&mut self, descriptors: &[QiDescriptor]) -> Result<(), &'static str> {
        let coherent = self.caps.coherent();
        let mmio = self.mmio_base;
        let qi = self.qi.as_mut().ok_or("vtd: QI not enabled")?;

        qi.seq = qi.seq.wrapping_add(1).max(1);
        let expected = qi.seq;
        let wait_desc = QiDescriptor::wait(qi.wait_page.0, expected);

        let ring_base = phys_to_virt(PhysAddr(qi.ring.0)).0 as *mut QiDescriptor;
        for &desc in descriptors.iter().chain(core::iter::once(&wait_desc)) {
            let slot = unsafe { ring_base.add(qi.tail) };
            unsafe {
                write_volatile(&raw mut (*slot).low, desc.low);
                write_volatile(&raw mut (*slot).high, desc.high);
            }
            flush_if_needed(coherent, slot as usize, 16);
            qi.tail = (qi.tail + 1) % QI_RING_ENTRIES;
        }

        fence(Ordering::SeqCst);
        write64(mmio, reg::IQT, (qi.tail * 16) as u64);

        let wait_ptr = phys_to_virt(PhysAddr(qi.wait_page.0)).0 as *const u32;
        for _ in 0..MAX_WAIT_ITERS {
            if unsafe { read_volatile(wait_ptr) } == expected {
                return Ok(());
            }
            let fsts = read32(mmio, reg::FSTS);
            if fsts & (fault::FSTS_IQE | fault::FSTS_ICE | fault::FSTS_ITE) != 0 {
                write32(
                    mmio,
                    reg::FSTS,
                    fsts & (fault::FSTS_IQE | fault::FSTS_ICE | fault::FSTS_ITE),
                );
                return Err("vtd: queued invalidation hardware error");
            }
            cpu::pause();
        }
        Err("vtd: queued invalidation timed out")
    }

    fn enable_ir(&mut self, enable_x2apic: bool) -> Result<(), &'static str> {
        if !self.caps.ir() || self.qi.is_none() {
            return Ok(());
        }
        let Some(_) = interrupt_controller::msi_destination() else {
            return Ok(());
        };
        let eime = enable_x2apic && self.caps.eim();

        let mut irt =
            InterruptRemapTable::new(self.caps.coherent()).ok_or("vtd: out of memory for IRTA")?;

        // Program IRTA register (with EIME=1 for x2APIC) and latch via SIRTP.
        write64(
            self.mmio_base,
            reg::IRTA,
            irta_reg(irt.table.0, IRTA_SIZE_ORDER, eime),
        );
        let gsts = read32(self.mmio_base, reg::GSTS) & gcmd::PRESERVE_MASK;
        write32(self.mmio_base, reg::GCMD, gsts | gcmd::SIRTP);
        self.wait_gsts(gcmd::SIRTP, gcmd::SIRTP)?;
        self.submit_qi(&[QiDescriptor::iec_global()])?;

        // Convert every active IOAPIC route governed by this unit to remappable
        // format before turning IRE on (CPU IF=0 here, so completely atomic).
        let routes = interrupt_controller::ioapic_routes();
        let mut ioapic_handles = Vec::new();
        for route in routes {
            let Some(&(_, ioapic_sid)) = self
                .ioapic_sids
                .iter()
                .find(|&&(id, _)| id == route.ioapic_id)
            else {
                continue;
            };
            let handle = irt
                .alloc_slot()
                .ok_or("vtd: out of IRTEs for IOAPIC routes")?;
            let irte = if eime {
                VtdIrte::remapped_x2apic(
                    u32::from(route.dest_apic_id),
                    route.vector,
                    route.level_triggered,
                    ioapic_sid,
                )
            } else {
                VtdIrte::remapped(
                    route.dest_apic_id,
                    route.vector,
                    route.level_triggered,
                    ioapic_sid,
                )
            };
            irt.write_entry(handle, irte, self.caps.coherent());
            let (low, high) = remappable_ioapic_rte(
                handle,
                route.vector,
                route.active_low,
                route.level_triggered,
                route.masked,
            );
            interrupt_controller::write_ioapic_rte_raw(route.ioapic_id, route.pin, low, high);
            ioapic_handles.push((route.ioapic_id, route.pin, handle));
        }

        // Enable Interrupt Remapping (`IRE = 1`) with Compatibility Format
        // Interrupts disabled (`CFI = 0`) so unremapped physical MSIs are blocked.
        let gsts = (read32(self.mmio_base, reg::GSTS) & gcmd::PRESERVE_MASK) & !gcmd::CFI;
        write32(self.mmio_base, reg::GCMD, gsts | gcmd::IRE);
        self.wait_gsts(gcmd::IRE, gcmd::IRE)?;
        self.submit_qi(&[QiDescriptor::iec_global()])?;

        self.x2apic_mode = eime;
        self.ioapic_handles = ioapic_handles;
        self.ir = Some(irt);
        Ok(())
    }

    pub fn alloc_msi_irte(
        &mut self,
        source_id: u16,
        dest_apic_id: u32,
        vector: u8,
    ) -> Option<RemappedMsi> {
        let coherent = self.caps.coherent();
        let x2apic = self.x2apic_mode;
        let unit_index = self.index;
        let handle = {
            let irt = self.ir.as_mut()?;
            let handle = irt.alloc_slot()?;
            let entry = if x2apic {
                VtdIrte::remapped_x2apic(dest_apic_id, vector, false, source_id)
            } else {
                VtdIrte::remapped(dest_apic_id as u8, vector, false, source_id)
            };
            irt.write_entry(handle, entry, coherent);
            handle
        };
        if let Err(error) = self.submit_qi(&[QiDescriptor::iec_index(handle, 0)]) {
            crate::kerror!("iommu: vtd IEC flush on alloc failed: {}", error);
        }
        Some(RemappedMsi {
            address_low: remappable_msi_address(handle),
            address_high: 0,
            data: 0,
            handle: IrHandle {
                unit_index,
                device_id: source_id,
                index: handle,
            },
        })
    }

    pub fn alloc_hpet_irte(
        &mut self,
        hpet_id: u8,
        dest_apic_id: u32,
        vector: u8,
    ) -> Option<RemappedMsi> {
        let sid = self
            .hpet_sids
            .iter()
            .find(|&&(id, _)| id == hpet_id)
            .map(|&(_, sid)| sid)?;
        self.alloc_msi_irte(sid, dest_apic_id, vector)
    }

    pub fn free_irte(&mut self, handle: u16) {
        let coherent = self.caps.coherent();
        if let Some(irt) = self.ir.as_mut() {
            irt.write_entry(handle, VtdIrte::EMPTY, coherent);
            irt.free_slot(handle);
        }
        if self.qi.is_some()
            && let Err(error) = self.submit_qi(&[QiDescriptor::iec_index(handle, 0)])
        {
            crate::kerror!("iommu: vtd IEC flush on free failed: {}", error);
        }
    }

    /// Live-update the destination APIC ID (and vector) of an active IRTE in
    /// place via a single atomic 64-bit `low` write + index-selective IEC flush.
    pub fn set_irte_affinity(
        &mut self,
        handle: u16,
        dest_apic_id: u32,
        vector: u8,
    ) -> Result<(), &'static str> {
        let coherent = self.caps.coherent();
        let x2apic = self.x2apic_mode;
        if !x2apic && dest_apic_id > u32::from(u8::MAX) {
            return Err("vtd: xAPIC IRTE destination exceeds 8-bit APIC ID");
        }
        let irt = self.ir.as_ref().ok_or("vtd: IR not enabled")?;
        let existing = irt
            .read_entry(handle)
            .filter(|entry| entry.is_present())
            .ok_or("vtd: IRTE handle not present")?;
        let updated = if x2apic {
            VtdIrte::remapped_x2apic(
                dest_apic_id,
                vector,
                existing.level_triggered(),
                existing.source_id(),
            )
        } else {
            VtdIrte::remapped(
                dest_apic_id as u8,
                vector,
                existing.level_triggered(),
                existing.source_id(),
            )
        };
        irt.write_low(handle, updated.low, coherent);
        self.submit_qi(&[QiDescriptor::iec_index(handle, 0)])
    }

    /// Live-retarget an IOAPIC pin owned by this unit to `dest_apic_id`.
    pub fn set_ioapic_affinity(
        &mut self,
        ioapic_id: u8,
        pin: u8,
        dest_apic_id: u32,
    ) -> Result<bool, &'static str> {
        let Some(&(_, _, handle)) = self
            .ioapic_handles
            .iter()
            .find(|&&(id, p, _)| id == ioapic_id && p == pin)
        else {
            return Ok(false);
        };
        let vector = self
            .ir
            .as_ref()
            .and_then(|irt| irt.read_entry(handle))
            .filter(|e| e.is_present())
            .ok_or("vtd: IOAPIC IRTE not present")?
            .vector();
        self.set_irte_affinity(handle, dest_apic_id, vector)?;
        Ok(true)
    }

    fn install_root_and_enable(
        &mut self,
        enable_ir: bool,
        enable_x2apic: bool,
    ) -> Result<(), &'static str> {
        self.disable_if_enabled()?;

        // Enable Queued Invalidation before invalidating caches or enabling IR.
        self.enable_qi()?;

        // Program legacy Root Table pointer and latch via SRTP.
        write64(self.mmio_base, reg::RTADDR, self.root_table.0);
        let gsts = read32(self.mmio_base, reg::GSTS) & gcmd::PRESERVE_MASK;
        write32(self.mmio_base, reg::GCMD, gsts | gcmd::SRTP);
        self.wait_gsts(gcmd::SRTP, gcmd::SRTP)?;

        // Global context-cache and IOTLB invalidations before enabling TE.
        self.invalidate_context_global()?;
        self.invalidate_iotlb_global()?;

        // Register fault reporting unit & arm fault MSI if APIC mode is active.
        self.setup_fault_reporting(enable_ir && enable_x2apic && self.caps.eim());

        // Enable DMA translation (`TE`).
        let gsts = read32(self.mmio_base, reg::GSTS) & gcmd::PRESERVE_MASK;
        write32(self.mmio_base, reg::GCMD, gsts | gcmd::TE);
        self.wait_gsts(gcmd::TE, gcmd::TE)?;

        // Enable Interrupt Remapping (and EIME=1 if x2APIC) if requested and supported.
        if enable_ir {
            self.enable_ir(enable_x2apic)?;
        }
        Ok(())
    }

    fn setup_fault_reporting(&mut self, x2apic_dest: bool) {
        let info = FaultUnitInfo {
            mmio_base: self.mmio_base,
            fro: self.caps.fault_reg_offset(),
            nfr: self.caps.num_fault_regs(),
            unit_index: self.index,
            segment: self.segment,
        };
        // Drain/clear any pre-existing fault records and overflow status.
        let mut init_batch = [None; FAULT_DRAIN_BATCH];
        let mut init_len = 0usize;
        drain_unit_faults(info, &mut init_batch, &mut init_len);
        for event in init_batch[..init_len].iter().flatten() {
            let _ = record_fault(*event);
        }
        {
            let mut table = FAULT_UNITS.lock();
            if table.count < MAX_FAULT_UNITS {
                let slot = table.count;
                table.units[slot] = Some(info);
                table.count += 1;
            }
        }

        if let Some(dest) = interrupt_controller::msi_destination()
            && let Some(vector) = vectors::allocate("vtd-fault", vtd_fault_irq)
        {
            write32(self.mmio_base, reg::FECTL, fault::FECTL_IM);
            write32(
                self.mmio_base,
                reg::FEADDR,
                msi::message_address(dest as u8),
            );
            write32(
                self.mmio_base,
                reg::FEUADDR,
                if x2apic_dest { dest & 0xffff_ff00 } else { 0 },
            );
            write32(self.mmio_base, reg::FEDATA, u32::from(vector));
            write32(self.mmio_base, reg::FECTL, 0);
            self.fault_vector = Some(vector);
        }
    }

    pub fn invalidate_context_global(&mut self) -> Result<(), &'static str> {
        self.flush_write_buffers();
        if self.qi.is_some() {
            return self.submit_qi(&[QiDescriptor::context_global()]);
        }
        write64(self.mmio_base, reg::CCMD, ccmd::global_invalidate());
        for _ in 0..MAX_WAIT_ITERS {
            if read64(self.mmio_base, reg::CCMD) & ccmd::ICC == 0 {
                return Ok(());
            }
            cpu::pause();
        }
        Err("vtd: context cache invalidation timed out")
    }

    pub fn invalidate_iotlb_global(&mut self) -> Result<(), &'static str> {
        self.flush_write_buffers();
        if self.qi.is_some() {
            return self.submit_qi(&[QiDescriptor::iotlb_global()]);
        }
        let iotlb_reg = self.caps.iotlb_reg_offset() + 0x08;
        write64(self.mmio_base, iotlb_reg, iotlb::global_invalidate());
        for _ in 0..MAX_WAIT_ITERS {
            if read64(self.mmio_base, iotlb_reg) & iotlb::IVT == 0 {
                return Ok(());
            }
            cpu::pause();
        }
        Err("vtd: global IOTLB invalidation timed out")
    }

    pub fn invalidate_iotlb_domain(&mut self, domain_id: u16) -> Result<(), &'static str> {
        self.flush_write_buffers();
        if self.qi.is_some() {
            return self.submit_qi(&[QiDescriptor::iotlb_domain(domain_id)]);
        }
        let iotlb_reg = self.caps.iotlb_reg_offset() + 0x08;
        write64(
            self.mmio_base,
            iotlb_reg,
            iotlb::domain_invalidate(domain_id),
        );
        for _ in 0..MAX_WAIT_ITERS {
            if read64(self.mmio_base, iotlb_reg) & iotlb::IVT == 0 {
                return Ok(());
            }
            cpu::pause();
        }
        Err("vtd: domain IOTLB invalidation timed out")
    }

    pub fn invalidate_iotlb_pages(
        &mut self,
        domain_id: u16,
        iova: u64,
        pages: usize,
    ) -> Result<(), &'static str> {
        // Fast path for a single 1 GiB huge page (`AM = 18`).
        if pages == PAGES_PER_1G && iova.is_multiple_of(PAGE_1G) && self.caps.mamv() >= 18 {
            if self.qi.is_some() {
                return self.submit_qi(&[QiDescriptor::iotlb_page(domain_id, iova, 18)]);
            }
            self.flush_write_buffers();
            let iva_reg = self.caps.iotlb_reg_offset();
            let iotlb_reg = iva_reg + 0x08;
            write64(self.mmio_base, iva_reg, iotlb::iva(iova, 18));
            write64(self.mmio_base, iotlb_reg, iotlb::page_invalidate(domain_id));
            for _ in 0..MAX_WAIT_ITERS {
                if read64(self.mmio_base, iotlb_reg) & iotlb::IVT == 0 {
                    return Ok(());
                }
                cpu::pause();
            }
            return Err("vtd: 1G IOTLB invalidation timed out");
        }

        // Fast path for a single 2 MiB huge page (`AM = 9`).
        if pages == PAGES_PER_2M && iova.is_multiple_of(PAGE_2M) && self.caps.mamv() >= 9 {
            if self.qi.is_some() {
                return self.submit_qi(&[QiDescriptor::iotlb_page(domain_id, iova, 9)]);
            }
            self.flush_write_buffers();
            let iva_reg = self.caps.iotlb_reg_offset();
            let iotlb_reg = iva_reg + 0x08;
            write64(self.mmio_base, iva_reg, iotlb::iva(iova, 9));
            write64(self.mmio_base, iotlb_reg, iotlb::page_invalidate(domain_id));
            for _ in 0..MAX_WAIT_ITERS {
                if read64(self.mmio_base, iotlb_reg) & iotlb::IVT == 0 {
                    return Ok(());
                }
                cpu::pause();
            }
            return Err("vtd: 2M IOTLB invalidation timed out");
        }

        // For large spans, a domain-selective flush is faster than looping.
        if pages > 16 {
            return self.invalidate_iotlb_domain(domain_id);
        }

        if self.qi.is_some() {
            let mut descs = [QiDescriptor::default(); 16];
            for (page, slot) in descs[..pages].iter_mut().enumerate() {
                *slot = QiDescriptor::iotlb_page(domain_id, iova + (page as u64) * 4096, 0);
            }
            return self.submit_qi(&descs[..pages]);
        }

        self.flush_write_buffers();
        let iva_reg = self.caps.iotlb_reg_offset();
        let iotlb_reg = iva_reg + 0x08;
        for page in 0..pages {
            write64(
                self.mmio_base,
                iva_reg,
                iotlb::iva(iova + (page as u64) * 4096, 0),
            );
            write64(self.mmio_base, iotlb_reg, iotlb::page_invalidate(domain_id));
            let mut done = false;
            for _ in 0..MAX_WAIT_ITERS {
                if read64(self.mmio_base, iotlb_reg) & iotlb::IVT == 0 {
                    done = true;
                    break;
                }
                cpu::pause();
            }
            if !done {
                return Err("vtd: page IOTLB invalidation timed out");
            }
        }
        Ok(())
    }

    /// Issue Device-TLB (PCIe ATS) invalidation descriptors via QI for every
    /// `(source_id, mip)` endpoint in `ats_rids`. Stack-allocated (zero heap).
    pub fn invalidate_dev_tlb(
        &mut self,
        ats_rids: &[(u16, u8)],
        iova: u64,
        pages: usize,
    ) -> Result<u64, &'static str> {
        if ats_rids.is_empty() || self.qi.is_none() || !self.caps.device_iotlb() {
            return Ok(0);
        }
        let mut issued = 0u64;
        for &(rid, mip) in ats_rids {
            if pages == PAGES_PER_1G && iova.is_multiple_of(PAGE_1G) {
                self.submit_qi(&[QiDescriptor::dev_tlb_sized(rid, mip, iova, PAGE_1G)])?;
                issued += 1;
            } else if pages == PAGES_PER_2M && iova.is_multiple_of(PAGE_2M) {
                self.submit_qi(&[QiDescriptor::dev_tlb_sized(rid, mip, iova, PAGE_2M)])?;
                issued += 1;
            } else if pages > 16 {
                self.submit_qi(&[QiDescriptor::dev_tlb_all(rid, mip)])?;
                issued += 1;
            } else {
                let mut descs = [QiDescriptor::default(); 16];
                for (page, slot) in descs[..pages].iter_mut().enumerate() {
                    *slot = QiDescriptor::dev_tlb_page(rid, mip, iova + (page as u64) * 4096);
                }
                self.submit_qi(&descs[..pages])?;
                issued += pages as u64;
            }
        }
        Ok(issued)
    }

    /// Program the Context Entry for 16-bit Requester ID `rid`.
    pub fn set_context_entry(&mut self, rid: u16, entry: ContextEntry) -> Result<(), &'static str> {
        let bus = (rid >> 8) as usize;
        let devfn = (rid & 0xff) as usize;

        let ctx_frame = if let Some(frame) = self.context_tables[bus] {
            frame
        } else {
            let frame = alloc_zeroed_page().ok_or("vtd: out of memory for context table")?;
            flush_if_needed(
                self.caps.coherent(),
                phys_to_virt(PhysAddr(frame.0)).0 as usize,
                4096,
            );
            let root_slot =
                unsafe { (phys_to_virt(PhysAddr(self.root_table.0)).0 as *mut RootEntry).add(bus) };
            let root_entry = RootEntry::present(frame.0);
            unsafe {
                write_volatile(&raw mut (*root_slot).high, root_entry.high);
                fence(Ordering::SeqCst);
                write_volatile(&raw mut (*root_slot).low, root_entry.low);
            }
            flush_if_needed(self.caps.coherent(), root_slot as usize, 16);
            self.context_tables[bus] = Some(frame);
            frame
        };

        let ctx_slot =
            unsafe { (phys_to_virt(PhysAddr(ctx_frame.0)).0 as *mut ContextEntry).add(devfn) };
        unsafe {
            if entry.is_present() {
                // Present install: write high (AW, DID) before low (Present bit).
                write_volatile(&raw mut (*ctx_slot).high, entry.high);
                fence(Ordering::SeqCst);
                write_volatile(&raw mut (*ctx_slot).low, entry.low);
            } else {
                // Present -> Not-Present clear (VT-d §6.5.3.1): clear low (P=0)
                // before zeroing high so hardware never sees P=1 with DID=0.
                write_volatile(&raw mut (*ctx_slot).low, entry.low);
                fence(Ordering::SeqCst);
                write_volatile(&raw mut (*ctx_slot).high, entry.high);
            }
        }
        flush_if_needed(self.caps.coherent(), ctx_slot as usize, 16);
        Ok(())
    }

    /// Atomically rebind every Requester ID in `rids` from `old_domain_id` to
    /// `(new_domain_id, new_slpt_phys)` per Intel VT-d §6.5.3.1 (clear ->
    /// flush context/IOTLB/dev-TLB -> install new context -> Caching-Mode flush).
    /// Returns the number of ATS Device-TLB invalidations issued.
    pub fn rebind_context_entries(
        &mut self,
        rids: &[u16],
        ats_rids: &[(u16, u8)],
        old_domain_id: u16,
        new_domain_id: u16,
        new_slpt_phys: u64,
    ) -> Result<u64, &'static str> {
        for &rid in rids {
            self.set_context_entry(rid, ContextEntry::default())?;
        }
        self.invalidate_context_global()?;
        self.invalidate_iotlb_domain(old_domain_id)?;
        let ats_flushed = if !ats_rids.is_empty() {
            self.invalidate_dev_tlb(ats_rids, 0, usize::MAX)?
        } else {
            0
        };
        for &rid in rids {
            let entry = if ats_rids.iter().any(|&(r, _)| r == rid) {
                ContextEntry::translated_ats(new_slpt_phys, new_domain_id, self.aw)
            } else {
                ContextEntry::translated(new_slpt_phys, new_domain_id, self.aw)
            };
            self.set_context_entry(rid, entry)?;
        }
        if self.caps.caching_mode() {
            self.invalidate_context_global()?;
            self.invalidate_iotlb_domain(new_domain_id)?;
        }
        Ok(ats_flushed)
    }
}

/// Resolve DMAR `DeviceScope` entries in `segment` against scanned PCI devices to 16-bit BDFs.
fn resolve_scopes(
    scopes: &[super::dmar::DeviceScope],
    segment: u16,
    devices: &[PciDevice],
) -> Vec<u16> {
    let mut bdfs = Vec::new();
    for scope in scopes {
        if scope.scope_type != SCOPE_PCI_ENDPOINT && scope.scope_type != SCOPE_PCI_SUB_HIERARCHY {
            continue;
        }
        if scope.path.is_empty() {
            continue;
        }
        let mut bus = scope.start_bus;
        let mut target = None;
        for (i, &(dev, func)) in scope.path.iter().enumerate() {
            let addr = Address::new_in_segment(segment, bus, dev, func);
            if i + 1 == scope.path.len() {
                target = Some(addr);
            } else if let Some(bridge) = devices
                .iter()
                .find(|d| d.address == addr && d.is_bridge())
                .and_then(|d| d.bridge_buses)
            {
                bus = bridge.0;
            } else {
                break;
            }
        }
        if let Some(addr) = target {
            if scope.scope_type == SCOPE_PCI_ENDPOINT {
                let rid = addr.requester_id();
                if !bdfs.contains(&rid) {
                    bdfs.push(rid);
                }
            } else if let Some(bridge) = devices.iter().find(|d| d.address == addr && d.is_bridge())
                && let Some((sec, sub)) = bridge.bridge_buses
            {
                for dev in devices.iter().filter(|d| {
                    d.address.segment == segment && (sec..=sub).contains(&d.address.bus)
                }) {
                    let rid = dev.address.requester_id();
                    if !bdfs.contains(&rid) {
                        bdfs.push(rid);
                    }
                }
            }
        }
    }
    bdfs
}

/// Resolve `SCOPE_IOAPIC` or `SCOPE_MSI_CAPABLE_HPET` entries in a DRHD into
/// `(enumeration_id, source_id)` pairs.
fn resolve_special_scopes(
    scopes: &[super::dmar::DeviceScope],
    segment: u16,
    scope_type: u8,
    devices: &[PciDevice],
) -> Vec<(u8, u16)> {
    let mut out = Vec::new();
    for scope in scopes {
        if scope.scope_type != scope_type {
            continue;
        }
        let sid = resolve_scope_sid(scope, |bus, dev, func| {
            let addr = Address::new_in_segment(segment, bus, dev, func);
            devices
                .iter()
                .find(|d| d.address == addr && d.is_bridge())
                .and_then(|d| d.bridge_buses.map(|(sec, _)| sec))
        });
        if let Some(sid) = sid {
            out.push((scope.enumeration_id, sid));
        }
    }
    out
}

const FAULT_DRAIN_BATCH: usize = 32;

fn drain_unit_faults(
    unit: FaultUnitInfo,
    out: &mut [Option<FaultEvent>; FAULT_DRAIN_BATCH],
    len: &mut usize,
) {
    let fsts = read32(unit.mmio_base, reg::FSTS);
    for slot in 0..unit.nfr {
        if *len >= FAULT_DRAIN_BATCH {
            break;
        }
        let offset = unit.fro + (slot as u64) * 16;
        let high = read64(unit.mmio_base, offset + 8);
        if high & (1 << 63) == 0 {
            continue;
        }
        let low = read64(unit.mmio_base, offset);
        // Write 1 to bit 63 of high word to clear the Fault bit (`F`).
        write64(unit.mmio_base, offset + 8, 1 << 63);
        if let Some(record) = VtdFaultRecord::decode(low, high) {
            out[*len] = Some(FaultEvent {
                unit: unit.unit_index,
                segment: unit.segment,
                source_id: record.source_id,
                address: record.fault_info,
                is_write: record.is_write,
                device_scoped: true,
                reason: record.reason,
                reason_str: VtdFaultRecord::reason_str(record.reason),
            });
            *len += 1;
        }
    }
    if fsts & fault::FSTS_PFO != 0 {
        write32(unit.mmio_base, reg::FSTS, fault::FSTS_PFO);
    }
}

fn vtd_fault_irq(_vector: u8) {
    poll_faults();
}

/// Drain pending faults across all registered VT-d units, releasing
/// `FAULT_UNITS` before recording events or waking `IO_WAIT`.
pub fn poll_faults() {
    let mut batch = [None; FAULT_DRAIN_BATCH];
    let mut len = 0usize;
    {
        let units = FAULT_UNITS.lock();
        for slot in 0..units.count {
            if let Some(info) = units.units[slot] {
                drain_unit_faults(info, &mut batch, &mut len);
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

/// Top-level Intel VT-d backend owning all DRHD units and RMRR metadata.
pub struct VtdBackend {
    pub units: Vec<VtdUnit>,
    pub rmrrs: Vec<(Rmrr, Vec<u16>)>,
}

/// Per-group table setup returned by [`VtdBackend::init`]:
/// `(group_id, unit_index, slpt, ats_rids)` where `ats_rids` lists `(rid, mip)`
/// pairs for PCIe ATS-enabled endpoints in this group.
pub type VtdGroupTable = (u16, usize, Option<Slpt>, Vec<(u16, u8)>);

impl VtdBackend {
    pub fn init(
        table: &DmarTable,
        devices: &[PciDevice],
        groups: &[IommuGroup],
        mode: IommuMode,
        intremap_requested: bool,
        x2apic_requested: bool,
        ats_requested: bool,
    ) -> Result<(Self, Vec<VtdGroupTable>), &'static str> {
        if table.drhds.is_empty() {
            return Err("vtd: DMAR has no DRHD units");
        }

        let mut units = Vec::with_capacity(table.drhds.len());
        for (idx, drhd) in table.drhds.iter().enumerate() {
            let unit = VtdUnit::new(idx as u8, drhd, devices)?;
            units.push(unit);
        }

        let rmrrs: Vec<(Rmrr, Vec<u16>)> = table
            .rmrrs
            .iter()
            .map(|rmrr| {
                (
                    rmrr.clone(),
                    resolve_scopes(&rmrr.scopes, rmrr.segment, devices),
                )
            })
            .collect();

        // Build per-group SLPTs (in Strict mode) and program context entries BEFORE enabling TE.
        let mut group_tables: Vec<VtdGroupTable> = Vec::with_capacity(groups.len());
        let mut ats_to_enable: Vec<Address> = Vec::new();
        for group in groups {
            let Some(unit_idx) =
                Self::find_unit_for_rids(&units, group.segment, &group.requester_ids)
            else {
                continue;
            };
            let aw = units[unit_idx].aw;
            let coherent = units[unit_idx].caps.coherent();
            let snoop = units[unit_idx].caps.snoop_control();
            let allow_1g = units[unit_idx].caps.supports_1g_pages();
            let allow_2m = units[unit_idx].caps.supports_2m_pages();
            let passthrough_ok = units[unit_idx].caps.pass_through();
            let unit_ats_ok =
                ats_requested && units[unit_idx].caps.device_iotlb() && units[unit_idx].caps.qi();
            let domain_id = group.id;

            match mode {
                IommuMode::Strict => {
                    let mut slpt =
                        Slpt::new(aw, coherent, snoop).ok_or("vtd: out of memory for SLPT")?;
                    // Identity-map any RMRR regions applicable to this group's devices.
                    for (rmrr, rids) in &rmrrs {
                        if rmrr.segment == group.segment
                            && group.requester_ids.iter().any(|rid| rids.contains(rid))
                        {
                            let start = rmrr.base_address & !0xfff;
                            let end = rmrr
                                .end_exclusive()
                                .checked_next_multiple_of(4096)
                                .unwrap_or(start);
                            let pages = ((end.saturating_sub(start)) / 4096) as usize;
                            if pages > 0 {
                                slpt.map_pages(
                                    start,
                                    start,
                                    pages,
                                    DmaAccess::READ_WRITE,
                                    allow_1g,
                                    allow_2m,
                                )?;
                            }
                        }
                    }
                    let mut ats_rids: Vec<(u16, u8)> = Vec::new();
                    if unit_ats_ok {
                        for &member in &group.members {
                            if let Some(cap) = crate::drivers::pci::ats_capability(member) {
                                let rid = member.requester_id();
                                if !ats_rids.iter().any(|&(r, _)| r == rid) {
                                    ats_rids.push((rid, cap.max_invs_pend()));
                                }
                                ats_to_enable.push(member);
                            }
                        }
                    }
                    let ctx_plain = ContextEntry::translated(slpt.root_phys(), domain_id, aw);
                    let ctx_ats = ContextEntry::translated_ats(slpt.root_phys(), domain_id, aw);
                    for &rid in &group.requester_ids {
                        let ctx = if ats_rids.iter().any(|&(r, _)| r == rid) {
                            ctx_ats
                        } else {
                            ctx_plain
                        };
                        units[unit_idx].set_context_entry(rid, ctx)?;
                    }
                    group_tables.push((group.id, unit_idx, Some(slpt), ats_rids));
                }
                IommuMode::Passthrough => {
                    if passthrough_ok {
                        let ctx = ContextEntry::passthrough(domain_id, aw);
                        for &rid in &group.requester_ids {
                            units[unit_idx].set_context_entry(rid, ctx)?;
                        }
                        group_tables.push((group.id, unit_idx, None, Vec::new()));
                    } else {
                        // Hardware lacks ECAP.PT: fall back to disabling TE for this unit.
                        return Err("vtd: passthrough requested but ECAP.PT not supported");
                    }
                }
                IommuMode::Off => {}
            }
        }

        // Only enable IR when requested, DMAR advertises IR, and every unit supports QI + IR.
        let enable_ir = intremap_requested
            && table.intr_remap_supported()
            && units.iter().all(|u| u.caps.qi() && u.caps.ir());
        let enable_x2apic = enable_ir
            && x2apic_requested
            && interrupt_controller::x2apic_supported()
            && units.iter().all(|u| u.caps.eim());

        // Now install root tables and enable translation (and IR/EIME if enabled) on every unit.
        for unit in &mut units {
            unit.install_root_and_enable(enable_ir, enable_x2apic)?;
        }

        // Enable PCIe ATS on endpoints AFTER `TE = 1` and QI are live so any
        // Translation Requests or Device-TLB invalidations are handled cleanly.
        for addr in ats_to_enable {
            if crate::drivers::pci::enable_ats(addr).is_some() {
                crate::kinfo!("iommu: vtd PCIe ATS enabled on {}", addr);
            } else {
                crate::kwarn!("iommu: vtd failed to enable PCIe ATS on {}", addr);
            }
        }

        // Transition Local APIC into x2APIC MSR mode AFTER EIME=1 and IRE=1 are live.
        if enable_x2apic
            && units.iter().all(|u| u.x2apic_enabled())
            && let Err(error) = interrupt_controller::enable_x2apic()
        {
            crate::kwarn!("iommu: vtd x2APIC handoff failed: {}", error);
        }

        Ok((Self { units, rmrrs }, group_tables))
    }

    pub fn qi_enabled(&self) -> bool {
        self.units.iter().any(|u| u.qi_enabled())
    }

    pub fn ir_enabled(&self) -> bool {
        self.units.iter().any(|u| u.ir_enabled())
    }

    pub fn x2apic_enabled(&self) -> bool {
        self.units.iter().any(|u| u.x2apic_enabled()) && interrupt_controller::x2apic_enabled()
    }

    pub fn hpet_count(&self) -> usize {
        self.units.iter().map(|u| u.hpet_sids.len()).sum()
    }

    fn find_unit_for_rids(units: &[VtdUnit], segment: u16, rids: &[u16]) -> Option<usize> {
        // Explicit scope match within the same PCI segment takes priority over INCLUDE_PCI_ALL.
        for (idx, unit) in units.iter().enumerate() {
            if unit.segment == segment
                && !unit.include_pci_all
                && rids.iter().any(|rid| unit.explicit_bdfs.contains(rid))
            {
                return Some(idx);
            }
        }
        units
            .iter()
            .position(|unit| unit.segment == segment && unit.include_pci_all)
    }

    pub fn rmrr_ranges_for(&self, segment: u16, rids: &[u16]) -> Vec<(u64, u64)> {
        let mut ranges = Vec::new();
        for (rmrr, scope_rids) in &self.rmrrs {
            if rmrr.segment == segment && rids.iter().any(|rid| scope_rids.contains(rid)) {
                ranges.push((rmrr.base_address, rmrr.end_exclusive()));
            }
        }
        ranges
    }
}
