//! AMD-Vi (`IVRS`) hardware DMA Remapping backend.

use super::amdvi_tables::{
    AmdCommand, AmdEvent, AmdPte, DeviceTableEntry, ctrl, dev_tab_base_reg, reg, ring_base_reg,
    status,
};
use super::group::IommuGroup;
use super::ivrs::{Ivhd, Ivmd, IvrsTable};
use super::{DmaAccess, FaultEvent, IommuMode, record_fault};
use crate::arch::x86_64::cpu;
use crate::drivers::pci::{self, Msi, device::PciDevice};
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

#[derive(Clone, Copy)]
struct EventUnitInfo {
    mmio_base: u64,
    event_log_virt: u64,
    unit_index: u8,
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
}

impl AmdPageTable {
    /// 4-level paging (`DTE.Mode = 4`, 48-bit IOVA).
    pub const LEVELS: u8 = 4;

    pub fn new() -> Option<Self> {
        let root = alloc_zeroed_pages(AllocationOrder::ZERO)?;
        Some(Self {
            root,
            mapped_pages: 0,
        })
    }

    pub fn root_phys(&self) -> u64 {
        self.root.0
    }

    pub fn mapped_pages(&self) -> usize {
        self.mapped_pages
    }

    fn table_ptr(frame_phys: u64) -> *mut AmdPte {
        phys_to_virt(PhysAddr(frame_phys)).0 as *mut AmdPte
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
        let top_level = (Self::LEVELS as usize) - 1;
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
                    let child = alloc_zeroed_pages(AllocationOrder::ZERO)
                        .ok_or("amdvi: out of memory for page table")?;
                    // Directory at `level` points to child at `level` (AMD-Vi
                    // NextLevel = 3 for PML4->PDPT, 2 for PDPT->PD, 1 for PD->PT).
                    let dir = AmdPte::directory(child.0, level as u8);
                    unsafe { write_volatile(slot, dir) };
                    child.0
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
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    /// Unmap `pages` 4 KiB pages starting at `iova`, pruning empty intermediate
    /// tables. Returns freed page-table frames to release after IOTLB flush.
    pub fn unmap_pages(&mut self, iova: u64, pages: usize) -> Vec<PhysFrame> {
        let top_level = (Self::LEVELS as usize) - 1;
        let mut freed_tables = Vec::new();

        for page in 0..pages {
            let cur_iova = iova + (page as u64) * 4096;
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
                unsafe { write_volatile(leaf_slot, AmdPte::EMPTY) };
                self.mapped_pages = self.mapped_pages.saturating_sub(1);
            }

            for level in 0..top_level {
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

/// One AMD-Vi IOMMU Hardware Unit (`IVHD`).
pub struct AmdViUnit {
    pub index: u8,
    pub ivhd: Ivhd,
    pub mmio_base: u64,
    dev_table: PhysFrame,
    dev_table_entries: usize,
    cmd_buf: PhysFrame,
    cmd_tail: usize,
    completion_page: PhysFrame,
    completion_seq: u64,
    event_log: PhysFrame,
    _event_msi: Option<Msi>,
    pub event_vector: Option<u8>,
}

impl AmdViUnit {
    fn new(index: u8, ivhd: &Ivhd, devices: &[PciDevice]) -> Result<Self, &'static str> {
        let mmio_base = map_mmio(PhysAddr(ivhd.iommu_base), reg::MMIO_SIZE)?.0;

        // Size Device Table to cover every discovered PCI bus (plus the IOMMU's own bus).
        let max_bus = devices
            .iter()
            .map(|d| d.address.bus)
            .max()
            .unwrap_or(0)
            .max((ivhd.device_id >> 8) as u8)
            .max(1);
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
            dev_table,
            dev_table_entries,
            cmd_buf,
            cmd_tail: 0,
            completion_page,
            completion_seq: 0,
            event_log,
            _event_msi: None,
            event_vector: None,
        })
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

    fn enable(
        &mut self,
        devices: &[PciDevice],
        configured_rids: &[u16],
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
                });
                table.count += 1;
            }
        }

        // Enable MSI on the AMD IOMMU PCI device itself if it exposes MSI capability.
        let mut control = ctrl::IOMMU_EN | ctrl::EVENT_LOG_EN | ctrl::CMD_BUF_EN | ctrl::COHERENT;
        if let Some(iommu_pci) = devices
            .iter()
            .find(|d| d.address.requester_id() == self.ivhd.device_id)
            && let Ok(msi) = pci::enable_msi(iommu_pci, "amdvi-event", amdvi_event_irq)
        {
            self.event_vector = Some(msi.vector());
            self._event_msi = Some(msi);
            control |= ctrl::EVENT_INT_EN;
        }

        write64(self.mmio_base, reg::CONTROL, control);

        // Flush all internal caches AND explicitly invalidate every programmed
        // Device Table Entry so hardware (and QEMU's per-device address-space
        // switch in `amdvi_inval_devtab_entry`) activates each DTE.
        let mut init_cmds = Vec::with_capacity(configured_rids.len() + 1);
        init_cmds.push(AmdCommand::invalidate_all());
        for &rid in configured_rids {
            init_cmds.push(AmdCommand::invalidate_devtab_entry(rid));
        }
        // Submit in bounded batches so we never overflow the 256-entry ring.
        for chunk in init_cmds.chunks(64) {
            self.submit_and_wait(chunk)?;
        }
        Ok(())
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
        if pages > 16 {
            return self.submit_and_wait(&[AmdCommand::invalidate_domain_pages(domain_id)]);
        }
        let mut cmds = Vec::with_capacity(pages);
        for page in 0..pages {
            cmds.push(AmdCommand::invalidate_page(
                domain_id,
                iova + (page as u64) * 4096,
            ));
        }
        self.submit_and_wait(&cmds)
    }
}

fn drain_unit_events(unit: EventUnitInfo) {
    let mut head = read64(unit.mmio_base, reg::EVT_LOG_HEAD) & (RING_BYTES - 1);
    let tail = read64(unit.mmio_base, reg::EVT_LOG_TAIL) & (RING_BYTES - 1);

    let mut processed = 0;
    while head != tail && processed < RING_ENTRIES {
        let entry_ptr = (unit.event_log_virt + head) as *const u32;
        let words = unsafe {
            [
                read_volatile(entry_ptr),
                read_volatile(entry_ptr.add(1)),
                read_volatile(entry_ptr.add(2)),
                read_volatile(entry_ptr.add(3)),
            ]
        };
        match AmdEvent::decode(words) {
            AmdEvent::IoPageFault {
                device_id,
                address,
                is_write,
                present,
                ..
            } => {
                record_fault(FaultEvent {
                    unit: unit.unit_index,
                    source_id: device_id,
                    address,
                    is_write,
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
                });
            }
            AmdEvent::Other {
                code,
                device_id,
                address,
            } => {
                record_fault(FaultEvent {
                    unit: unit.unit_index,
                    source_id: device_id,
                    address,
                    is_write: false,
                    reason: code,
                    reason_str: AmdEvent::code_str(code),
                });
            }
        }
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

/// Drain pending events across all registered AMD-Vi units.
pub fn poll_faults() {
    let units = EVENT_UNITS.lock();
    for slot in 0..units.count {
        if let Some(info) = units.units[slot] {
            drain_unit_events(info);
        }
    }
}

/// Top-level AMD-Vi backend owning all IVHD units and IVMD metadata.
pub struct AmdViBackend {
    pub units: Vec<AmdViUnit>,
    pub ivmds: Vec<Ivmd>,
}

/// Per-group table setup returned by [`AmdViBackend::init`]: `(group_id, unit_index, pt)`.
pub type AmdGroupTable = (u16, usize, Option<AmdPageTable>);

impl AmdViBackend {
    pub fn init(
        table: &IvrsTable,
        devices: &[PciDevice],
        groups: &[IommuGroup],
        mode: IommuMode,
    ) -> Result<(Self, Vec<AmdGroupTable>), &'static str> {
        if table.ivhds.is_empty() {
            return Err("amdvi: IVRS has no IVHD units");
        }

        let mut units = Vec::with_capacity(table.ivhds.len());
        for (idx, ivhd) in table.ivhds.iter().enumerate() {
            let unit = AmdViUnit::new(idx as u8, ivhd, devices)?;
            units.push(unit);
        }

        let ivmds = table.ivmds.clone();
        let mut group_tables: Vec<(u16, usize, Option<AmdPageTable>)> =
            Vec::with_capacity(groups.len());

        let mut unit_rids: Vec<Vec<u16>> = (0..units.len()).map(|_| Vec::new()).collect();

        // Pre-populate DTEs for every group before enabling IOMMU.
        for group in groups {
            // Leave the IOMMU's own PCI device(s) in passthrough so its MSI/config stay unaffected.
            let is_iommu_dev = units
                .iter()
                .any(|u| group.requester_ids.contains(&u.ivhd.device_id));
            let Some(unit_idx) = Self::find_unit_for_rids(&units, &group.requester_ids) else {
                continue;
            };
            let domain_id = group.id;

            if is_iommu_dev || mode == IommuMode::Passthrough {
                let dte = DeviceTableEntry::passthrough(domain_id);
                for &rid in &group.requester_ids {
                    units[unit_idx].set_dte(rid, dte)?;
                    unit_rids[unit_idx].push(rid);
                }
                group_tables.push((group.id, unit_idx, None));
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
                            )?;
                        }
                    }
                }
                let dte =
                    DeviceTableEntry::translated(pt.root_phys(), domain_id, AmdPageTable::LEVELS);
                for &rid in &group.requester_ids {
                    units[unit_idx].set_dte(rid, dte)?;
                    unit_rids[unit_idx].push(rid);
                }
                group_tables.push((group.id, unit_idx, Some(pt)));
            }
        }

        // Enable every unit, invalidate all caches + every programmed DTE.
        for (unit, rids) in units.iter_mut().zip(unit_rids.iter()) {
            unit.enable(devices, rids)?;
        }

        Ok((Self { units, ivmds }, group_tables))
    }

    fn find_unit_for_rids(units: &[AmdViUnit], rids: &[u16]) -> Option<usize> {
        for (idx, unit) in units.iter().enumerate() {
            if rids.iter().any(|&rid| unit.ivhd.covers(rid)) {
                return Some(idx);
            }
        }
        // Fallback to unit 0 if firmware omitted explicit device ranges.
        (!units.is_empty()).then_some(0)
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
