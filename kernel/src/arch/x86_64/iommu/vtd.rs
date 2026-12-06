//! Intel VT-d (`DMAR`) hardware DMA Remapping backend.

use super::dmar::{DmarTable, Drhd, Rmrr, SCOPE_PCI_ENDPOINT, SCOPE_PCI_SUB_HIERARCHY};
use super::group::IommuGroup;
use super::vtd_tables::{
    AddressWidth, ContextEntry, RootEntry, SlptEntry, VtdCaps, VtdFaultRecord, ccmd, fault, gcmd,
    iotlb, pmen, reg,
};
use super::{DmaAccess, FaultEvent, IommuMode, record_fault};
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

#[derive(Clone, Copy)]
struct FaultUnitInfo {
    mmio_base: u64,
    fro: u64,
    nfr: usize,
    unit_index: u8,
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
        })
    }

    pub fn root_phys(&self) -> u64 {
        self.root.0
    }

    pub fn mapped_pages(&self) -> usize {
        self.mapped_pages
    }

    fn table_ptr(frame_phys: u64) -> *mut SlptEntry {
        phys_to_virt(PhysAddr(frame_phys)).0 as *mut SlptEntry
    }

    fn level_index(iova: u64, level: usize) -> usize {
        ((iova >> (12 + level * 9)) & 0x1ff) as usize
    }

    /// Map `pages` contiguous 4 KiB pages starting at `iova` -> `phys`.
    pub fn map_pages(
        &mut self,
        iova: u64,
        phys: u64,
        pages: usize,
        access: DmaAccess,
    ) -> Result<(), &'static str> {
        let top_level = self.aw.levels() - 1;
        for page in 0..pages {
            let offset = (page as u64) * 4096;
            let cur_iova = iova + offset;
            let cur_phys = phys + offset;

            let mut table_phys = self.root.0;
            for level in (1..=top_level).rev() {
                let idx = Self::level_index(cur_iova, level);
                let slot = unsafe { Self::table_ptr(table_phys).add(idx) };
                let entry = unsafe { read_volatile(slot) };
                table_phys = if entry.is_present() {
                    entry.phys()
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
                    child.0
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
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    /// Unmap `pages` 4 KiB pages starting at `iova`, pruning any now-empty
    /// intermediate page tables. Returns freed page-table frames to release
    /// **after** IOTLB invalidation completes.
    pub fn unmap_pages(&mut self, iova: u64, pages: usize) -> Vec<PhysFrame> {
        let top_level = self.aw.levels() - 1;
        let mut freed_tables = Vec::new();

        for page in 0..pages {
            let cur_iova = iova + (page as u64) * 4096;
            // Record the walk path `(table_phys, index)` from top down to level 0.
            let mut path = [(0u64, 0usize); 4];
            let mut table_phys = self.root.0;
            let mut reached_leaf = true;
            for level in (0..=top_level).rev() {
                let idx = Self::level_index(cur_iova, level);
                path[level] = (table_phys, idx);
                if level > 0 {
                    let entry = unsafe { read_volatile(Self::table_ptr(table_phys).add(idx)) };
                    if !entry.is_present() {
                        reached_leaf = false;
                        break;
                    }
                    table_phys = entry.phys();
                }
            }
            if !reached_leaf {
                continue;
            }

            let (pt_phys, leaf_idx) = path[0];
            let leaf_slot = unsafe { Self::table_ptr(pt_phys).add(leaf_idx) };
            if unsafe { read_volatile(leaf_slot) }.is_present() {
                unsafe { write_volatile(leaf_slot, SlptEntry::EMPTY) };
                flush_if_needed(self.coherent, leaf_slot as usize, 8);
                self.mapped_pages = self.mapped_pages.saturating_sub(1);
            }

            // Prune empty non-root page tables upward.
            for level in 0..top_level {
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

/// One Intel VT-d DMA Remapping Hardware Unit (`DRHD`).
pub struct VtdUnit {
    pub index: u8,
    pub register_base: u64,
    pub mmio_base: u64,
    pub segment: u16,
    pub include_pci_all: bool,
    pub explicit_bdfs: Vec<u16>,
    pub caps: VtdCaps,
    pub aw: AddressWidth,
    root_table: PhysFrame,
    /// Allocated 4 KiB Context Tables, indexed by PCI bus number (`0..256`).
    context_tables: [Option<PhysFrame>; 256],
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

        let explicit_bdfs = resolve_scopes(&drhd.scopes, devices);

        Ok(Self {
            index,
            register_base: drhd.register_base,
            mmio_base,
            segment: drhd.segment,
            include_pci_all: drhd.include_pci_all(),
            explicit_bdfs,
            caps,
            aw,
            root_table,
            context_tables: [None; 256],
            fault_vector: None,
        })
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
        if gsts & gcmd::TE != 0 {
            let cmd = (gsts & gcmd::PRESERVE_MASK) & !gcmd::TE;
            write32(self.mmio_base, reg::GCMD, cmd);
            self.wait_gsts(gcmd::TE, 0)?;
        }
        Ok(())
    }

    fn install_root_and_enable(&mut self) -> Result<(), &'static str> {
        self.disable_if_enabled()?;

        // Program legacy Root Table pointer and latch via SRTP.
        write64(self.mmio_base, reg::RTADDR, self.root_table.0);
        let gsts = read32(self.mmio_base, reg::GSTS) & gcmd::PRESERVE_MASK;
        write32(self.mmio_base, reg::GCMD, gsts | gcmd::SRTP);
        self.wait_gsts(gcmd::SRTP, gcmd::SRTP)?;

        // Global context-cache and IOTLB invalidations before enabling TE.
        self.invalidate_context_global()?;
        self.invalidate_iotlb_global()?;

        // Register fault reporting unit & arm fault MSI if APIC mode is active.
        self.setup_fault_reporting();

        // Enable DMA translation (`TE`).
        let gsts = read32(self.mmio_base, reg::GSTS) & gcmd::PRESERVE_MASK;
        write32(self.mmio_base, reg::GCMD, gsts | gcmd::TE);
        self.wait_gsts(gcmd::TE, gcmd::TE)?;
        Ok(())
    }

    fn setup_fault_reporting(&mut self) {
        // Drain/clear any pre-existing fault records and overflow status.
        drain_unit_faults(FaultUnitInfo {
            mmio_base: self.mmio_base,
            fro: self.caps.fault_reg_offset(),
            nfr: self.caps.num_fault_regs(),
            unit_index: self.index,
        });

        let info = FaultUnitInfo {
            mmio_base: self.mmio_base,
            fro: self.caps.fault_reg_offset(),
            nfr: self.caps.num_fault_regs(),
            unit_index: self.index,
        };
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
            write32(self.mmio_base, reg::FEADDR, msi::message_address(dest));
            write32(self.mmio_base, reg::FEUADDR, 0);
            write32(self.mmio_base, reg::FEDATA, u32::from(vector));
            write32(self.mmio_base, reg::FECTL, 0);
            self.fault_vector = Some(vector);
        }
    }

    pub fn invalidate_context_global(&self) -> Result<(), &'static str> {
        self.flush_write_buffers();
        write64(self.mmio_base, reg::CCMD, ccmd::global_invalidate());
        for _ in 0..MAX_WAIT_ITERS {
            if read64(self.mmio_base, reg::CCMD) & ccmd::ICC == 0 {
                return Ok(());
            }
            cpu::pause();
        }
        Err("vtd: context cache invalidation timed out")
    }

    pub fn invalidate_iotlb_global(&self) -> Result<(), &'static str> {
        self.flush_write_buffers();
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

    pub fn invalidate_iotlb_domain(&self, domain_id: u16) -> Result<(), &'static str> {
        self.flush_write_buffers();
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
        &self,
        domain_id: u16,
        iova: u64,
        pages: usize,
    ) -> Result<(), &'static str> {
        self.flush_write_buffers();
        let iva_reg = self.caps.iotlb_reg_offset();
        let iotlb_reg = iva_reg + 0x08;
        // For large spans, a domain-selective flush is faster than looping.
        if pages > 16 {
            return self.invalidate_iotlb_domain(domain_id);
        }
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
            // Write high (AW, DID) before low (Present bit).
            write_volatile(&raw mut (*ctx_slot).high, entry.high);
            fence(Ordering::SeqCst);
            write_volatile(&raw mut (*ctx_slot).low, entry.low);
        }
        flush_if_needed(self.caps.coherent(), ctx_slot as usize, 16);
        Ok(())
    }
}

/// Resolve DMAR `DeviceScope` entries against scanned PCI devices to 16-bit BDFs.
fn resolve_scopes(scopes: &[super::dmar::DeviceScope], devices: &[PciDevice]) -> Vec<u16> {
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
            let addr = Address::new(bus, dev, func);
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
                for dev in devices
                    .iter()
                    .filter(|d| (sec..=sub).contains(&d.address.bus))
                {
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

fn drain_unit_faults(unit: FaultUnitInfo) {
    let fsts = read32(unit.mmio_base, reg::FSTS);
    for slot in 0..unit.nfr {
        let offset = unit.fro + (slot as u64) * 16;
        let high = read64(unit.mmio_base, offset + 8);
        if high & (1 << 63) == 0 {
            continue;
        }
        let low = read64(unit.mmio_base, offset);
        // Write 1 to bit 63 of high word to clear the Fault bit (`F`).
        write64(unit.mmio_base, offset + 8, 1 << 63);
        if let Some(record) = VtdFaultRecord::decode(low, high) {
            let event = FaultEvent {
                unit: unit.unit_index,
                source_id: record.source_id,
                address: record.fault_info,
                is_write: record.is_write,
                reason: record.reason,
                reason_str: VtdFaultRecord::reason_str(record.reason),
            };
            record_fault(event);
        }
    }
    if fsts & fault::FSTS_PFO != 0 {
        write32(unit.mmio_base, reg::FSTS, fault::FSTS_PFO);
    }
}

fn vtd_fault_irq(_vector: u8) {
    poll_faults();
}

/// Drain pending faults across all registered VT-d units.
pub fn poll_faults() {
    let units = FAULT_UNITS.lock();
    for slot in 0..units.count {
        if let Some(info) = units.units[slot] {
            drain_unit_faults(info);
        }
    }
}

/// Top-level Intel VT-d backend owning all DRHD units and RMRR metadata.
pub struct VtdBackend {
    pub units: Vec<VtdUnit>,
    pub rmrrs: Vec<(Rmrr, Vec<u16>)>,
}

/// Per-group table setup returned by [`VtdBackend::init`]: `(group_id, unit_index, slpt)`.
pub type VtdGroupTable = (u16, usize, Option<Slpt>);

impl VtdBackend {
    pub fn init(
        table: &DmarTable,
        devices: &[PciDevice],
        groups: &[IommuGroup],
        mode: IommuMode,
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
            .map(|rmrr| (rmrr.clone(), resolve_scopes(&rmrr.scopes, devices)))
            .collect();

        // Build per-group SLPTs (in Strict mode) and program context entries BEFORE enabling TE.
        let mut group_tables: Vec<(u16, usize, Option<Slpt>)> = Vec::with_capacity(groups.len());
        for group in groups {
            let Some(unit_idx) = Self::find_unit_for_rids(&units, &group.requester_ids) else {
                continue;
            };
            let aw = units[unit_idx].aw;
            let coherent = units[unit_idx].caps.coherent();
            let snoop = units[unit_idx].caps.snoop_control();
            let passthrough_ok = units[unit_idx].caps.pass_through();
            let domain_id = group.id;

            match mode {
                IommuMode::Strict => {
                    let mut slpt =
                        Slpt::new(aw, coherent, snoop).ok_or("vtd: out of memory for SLPT")?;
                    // Identity-map any RMRR regions applicable to this group's devices.
                    for (rmrr, rids) in &rmrrs {
                        if group.requester_ids.iter().any(|rid| rids.contains(rid)) {
                            let start = rmrr.base_address & !0xfff;
                            let end = rmrr
                                .end_exclusive()
                                .checked_next_multiple_of(4096)
                                .unwrap_or(start);
                            let pages = ((end.saturating_sub(start)) / 4096) as usize;
                            if pages > 0 {
                                slpt.map_pages(start, start, pages, DmaAccess::READ_WRITE)?;
                            }
                        }
                    }
                    let ctx = ContextEntry::translated(slpt.root_phys(), domain_id, aw);
                    for &rid in &group.requester_ids {
                        units[unit_idx].set_context_entry(rid, ctx)?;
                    }
                    group_tables.push((group.id, unit_idx, Some(slpt)));
                }
                IommuMode::Passthrough => {
                    if passthrough_ok {
                        let ctx = ContextEntry::passthrough(domain_id, aw);
                        for &rid in &group.requester_ids {
                            units[unit_idx].set_context_entry(rid, ctx)?;
                        }
                        group_tables.push((group.id, unit_idx, None));
                    } else {
                        // Hardware lacks ECAP.PT: fall back to disabling TE for this unit.
                        return Err("vtd: passthrough requested but ECAP.PT not supported");
                    }
                }
                IommuMode::Off => {}
            }
        }

        // Now install root tables and enable translation on every unit.
        for unit in &mut units {
            unit.install_root_and_enable()?;
        }

        Ok((Self { units, rmrrs }, group_tables))
    }

    fn find_unit_for_rids(units: &[VtdUnit], rids: &[u16]) -> Option<usize> {
        // Explicit scope match takes priority over INCLUDE_PCI_ALL.
        for (idx, unit) in units.iter().enumerate() {
            if !unit.include_pci_all && rids.iter().any(|rid| unit.explicit_bdfs.contains(rid)) {
                return Some(idx);
            }
        }
        units.iter().position(|unit| unit.include_pci_all)
    }

    pub fn rmrr_ranges_for(&self, rids: &[u16]) -> Vec<(u64, u64)> {
        let mut ranges = Vec::new();
        for (rmrr, scope_rids) in &self.rmrrs {
            if rids.iter().any(|rid| scope_rids.contains(rid)) {
                ranges.push((rmrr.base_address, rmrr.end_exclusive()));
            }
        }
        ranges
    }
}
