//! Hardware IOMMU (DMA Remapping) subsystem for `x86_64`.
//!
//! Supports both **Intel VT-d** (ACPI `DMAR`) and **AMD-Vi** (ACPI `IVRS`)
//! behind a unified domain/IOVA manager.
//!
//! Pure submodules (`dmar`, `ivrs`, `iova`, `group`, `vtd_tables`,
//! `amdvi_tables`) are compiled into `tools/host-tests` under `#[cfg(host_model)]`.

pub mod amdvi_tables;
pub mod dmar;
pub mod group;
pub mod iova;
pub mod ivrs;
pub mod vtd_tables;

#[cfg(not(host_model))]
mod amdvi;
#[cfg(not(host_model))]
mod vtd;

#[cfg(not(host_model))]
mod kernel {
    use super::amdvi::{AmdPageTable, AmdViBackend};
    use super::dmar;
    use super::group::{AliasHint, IommuGroup, build_groups};
    use super::iova::IovaAllocator;
    use super::ivrs::{self, IvhdDeviceEntry};
    use super::vtd::{Slpt, VtdBackend};
    use crate::arch::x86_64::acpi;
    use crate::drivers::pci::{config::Address, device::PciDevice};
    pub use crate::mm::dma::DmaAccess;
    use crate::mm::dma::{DmaConstraints, DmaError};
    use crate::mm::frame::{self, AllocationOrder, PhysAddr, PhysFrame};
    use crate::sync::IrqSpinMutex;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::fmt::Write;
    use core::sync::atomic::{AtomicU64, Ordering};

    const FAULT_RING_CAPACITY: usize = 32;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum IommuMode {
        Strict,
        Passthrough,
        Off,
    }

    impl IommuMode {
        pub const fn as_str(self) -> &'static str {
            match self {
                Self::Strict => "strict",
                Self::Passthrough => "passthrough",
                Self::Off => "off",
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum BackendKind {
        None,
        IntelVtd,
        AmdVi,
    }

    impl BackendKind {
        pub const fn as_str(self) -> &'static str {
            match self {
                Self::None => "none",
                Self::IntelVtd => "intel-vtd",
                Self::AmdVi => "amd-vi",
            }
        }
    }

    /// Recorded hardware DMA fault event (VT-d FRCD or AMD-Vi Event Log).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct FaultEvent {
        pub unit: u8,
        pub source_id: u16,
        pub address: u64,
        pub is_write: bool,
        pub reason: u8,
        pub reason_str: &'static str,
    }

    /// Handle owned by a [`crate::mm::dma::DmaBuffer`] for unmapping on drop.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct DmaMapping {
        pub domain_id: u16,
        pub iova: u64,
        pub pages: usize,
    }

    struct FaultRing {
        entries: [Option<FaultEvent>; FAULT_RING_CAPACITY],
        next: usize,
    }

    impl FaultRing {
        const fn new() -> Self {
            Self {
                entries: [None; FAULT_RING_CAPACITY],
                next: 0,
            }
        }

        fn push(&mut self, event: FaultEvent) {
            self.entries[self.next] = Some(event);
            self.next = (self.next + 1) % FAULT_RING_CAPACITY;
        }

        fn snapshot(&self) -> Vec<FaultEvent> {
            let mut out = Vec::new();
            for offset in 0..FAULT_RING_CAPACITY {
                let idx = (self.next + offset) % FAULT_RING_CAPACITY;
                if let Some(event) = self.entries[idx] {
                    out.push(event);
                }
            }
            out
        }
    }

    static FAULT_COUNT: AtomicU64 = AtomicU64::new(0);
    static FAULT_RING: IrqSpinMutex<FaultRing> = IrqSpinMutex::new(FaultRing::new());

    pub(super) fn record_fault(event: FaultEvent) {
        let count = FAULT_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        FAULT_RING.lock().push(event);
        if count <= 16 {
            let addr = Address::from_requester_id(event.source_id);
            crate::kwarn!(
                "iommu: fault unit={} dev={} {} iova={:#x} reason={:#x} ({})",
                event.unit,
                addr,
                if event.is_write { "WRITE" } else { "READ" },
                event.address,
                event.reason,
                event.reason_str
            );
        } else if count == 17 {
            crate::kwarn!("iommu: further DMA fault logs suppressed (see /proc/iommu)");
        }
    }

    enum DomainTable {
        Vtd(Slpt),
        AmdVi(AmdPageTable),
        Passthrough,
    }

    impl DomainTable {
        fn mapped_pages(&self) -> usize {
            match self {
                Self::Vtd(slpt) => slpt.mapped_pages(),
                Self::AmdVi(pt) => pt.mapped_pages(),
                Self::Passthrough => 0,
            }
        }
    }

    struct Domain {
        id: u16,
        unit_index: usize,
        members: Vec<Address>,
        requester_ids: Vec<u16>,
        iova: Option<IovaAllocator>,
        reserved_regions: usize,
        table: DomainTable,
    }

    enum Backend {
        None,
        IntelVtd(VtdBackend),
        AmdVi(AmdViBackend),
    }

    struct IommuState {
        mode: IommuMode,
        backend: Backend,
        domains: Vec<Domain>,
    }

    impl IommuState {
        const fn empty() -> Self {
            Self {
                mode: IommuMode::Strict,
                backend: Backend::None,
                domains: Vec::new(),
            }
        }

        fn backend_kind(&self) -> BackendKind {
            match self.backend {
                Backend::None => BackendKind::None,
                Backend::IntelVtd(_) => BackendKind::IntelVtd,
                Backend::AmdVi(_) => BackendKind::AmdVi,
            }
        }
    }

    static STATE: IrqSpinMutex<IommuState> = IrqSpinMutex::new(IommuState::empty());

    fn parse_cmdline_mode() -> IommuMode {
        match crate::cmdline::params().get("saeos.iommu") {
            None | Some("strict") => IommuMode::Strict,
            Some("passthrough") | Some("pt") => IommuMode::Passthrough,
            Some("off") | Some("disabled") => IommuMode::Off,
            Some(other) => {
                crate::kwarn!("iommu: unknown saeos.iommu={:?}; using strict mode", other);
                IommuMode::Strict
            }
        }
    }

    /// Discover firmware IOMMU tables (`DMAR` / `IVRS`), build PCI isolation
    /// groups, and activate DMA remapping before PCI drivers probe.
    pub fn init(rsdp_addr: Option<u64>, devices: &[PciDevice]) {
        let mode = parse_cmdline_mode();
        let mut state = STATE.lock();
        state.mode = mode;

        if mode == IommuMode::Off {
            crate::kinfo!("iommu: disabled via saeos.iommu=off");
            return;
        }
        let Some(rsdp) = rsdp_addr else {
            crate::kinfo!("iommu: no ACPI RSDP; DMA remapping inactive");
            return;
        };

        // 1. Try Intel VT-d (`DMAR`).
        if let Some(dmar_bytes) = unsafe { acpi::find_table(rsdp, b"DMAR") } {
            match dmar::parse(&dmar_bytes) {
                Ok(table) => {
                    let groups = build_groups(devices, &[]);
                    match VtdBackend::init(&table, devices, &groups, mode) {
                        Ok((backend, group_tables)) => {
                            let domains = build_vtd_domains(&backend, &groups, group_tables, mode);
                            let unit_count = backend.units.len();
                            let aw = backend.units[0].aw.bits();
                            let domain_count = domains.len();
                            state.backend = Backend::IntelVtd(backend);
                            state.domains = domains;
                            crate::kinfo!(
                                "iommu: intel-vtd active (mode={}, {} unit(s), {}-bit AW, {} domains)",
                                mode.as_str(),
                                unit_count,
                                aw,
                                domain_count
                            );
                            return;
                        }
                        Err(error) => {
                            crate::kerror!("iommu: intel-vtd init failed: {}", error);
                        }
                    }
                }
                Err(error) => {
                    crate::kerror!("iommu: DMAR parse failed: {:?}", error);
                }
            }
        }

        // 2. Try AMD-Vi (`IVRS`).
        if let Some(ivrs_bytes) = unsafe { acpi::find_table(rsdp, b"IVRS") } {
            match ivrs::parse(&ivrs_bytes) {
                Ok(table) => {
                    let alias_hints = collect_ivrs_aliases(&table);
                    let groups = build_groups(devices, &alias_hints);
                    match AmdViBackend::init(&table, devices, &groups, mode) {
                        Ok((backend, group_tables)) => {
                            let domains =
                                build_amdvi_domains(&backend, &groups, group_tables, mode);
                            let unit_count = backend.units.len();
                            let domain_count = domains.len();
                            state.backend = Backend::AmdVi(backend);
                            state.domains = domains;
                            crate::kinfo!(
                                "iommu: amd-vi active (mode={}, {} unit(s), 48-bit AW, {} domains)",
                                mode.as_str(),
                                unit_count,
                                domain_count
                            );
                            return;
                        }
                        Err(error) => {
                            crate::kerror!("iommu: amd-vi init failed: {}", error);
                        }
                    }
                }
                Err(error) => {
                    crate::kerror!("iommu: IVRS parse failed: {:?}", error);
                }
            }
        }

        crate::kinfo!("iommu: no DMAR or IVRS table found; using direct physical DMA");
    }

    fn collect_ivrs_aliases(table: &ivrs::IvrsTable) -> Vec<AliasHint> {
        let mut hints = Vec::new();
        for ivhd in &table.ivhds {
            for entry in &ivhd.entries {
                match *entry {
                    IvhdDeviceEntry::AliasSelect { dev_id, alias_id } => {
                        hints.push(AliasHint { dev_id, alias_id });
                    }
                    IvhdDeviceEntry::AliasRange {
                        start,
                        end,
                        alias_id,
                    } => {
                        for dev_id in start..=end {
                            hints.push(AliasHint { dev_id, alias_id });
                        }
                    }
                    _ => {}
                }
            }
        }
        hints
    }

    fn build_vtd_domains(
        backend: &VtdBackend,
        groups: &[IommuGroup],
        group_tables: Vec<(u16, usize, Option<Slpt>)>,
        mode: IommuMode,
    ) -> Vec<Domain> {
        let mut domains = Vec::with_capacity(group_tables.len());
        for (group_id, unit_index, slpt) in group_tables {
            let Some(group) = groups.iter().find(|g| g.id == group_id) else {
                continue;
            };
            let rmrr_ranges = backend.rmrr_ranges_for(&group.requester_ids);
            let reserved_regions = rmrr_ranges.len();
            let (iova, table) = match (mode, slpt) {
                (IommuMode::Strict, Some(slpt)) => {
                    let mut alloc = IovaAllocator::new(backend.units[unit_index].aw.bits());
                    for (start, end) in rmrr_ranges {
                        alloc.reserve(start, end);
                    }
                    (Some(alloc), DomainTable::Vtd(slpt))
                }
                _ => (None, DomainTable::Passthrough),
            };
            domains.push(Domain {
                id: group.id,
                unit_index,
                members: group.members.clone(),
                requester_ids: group.requester_ids.clone(),
                iova,
                reserved_regions,
                table,
            });
        }
        domains
    }

    fn build_amdvi_domains(
        backend: &AmdViBackend,
        groups: &[IommuGroup],
        group_tables: Vec<(u16, usize, Option<AmdPageTable>)>,
        mode: IommuMode,
    ) -> Vec<Domain> {
        let mut domains = Vec::with_capacity(group_tables.len());
        for (group_id, unit_index, pt) in group_tables {
            let Some(group) = groups.iter().find(|g| g.id == group_id) else {
                continue;
            };
            let ivmd_ranges = backend.ivmd_ranges_for(&group.requester_ids);
            let reserved_regions = ivmd_ranges.len();
            let (iova, table) = match (mode, pt) {
                (IommuMode::Strict, Some(pt)) => {
                    let mut alloc = IovaAllocator::new(48);
                    for (start, end) in ivmd_ranges {
                        alloc.reserve(start, end);
                    }
                    (Some(alloc), DomainTable::AmdVi(pt))
                }
                _ => (None, DomainTable::Passthrough),
            };
            domains.push(Domain {
                id: group.id,
                unit_index,
                members: group.members.clone(),
                requester_ids: group.requester_ids.clone(),
                iova,
                reserved_regions,
                table,
            });
        }
        domains
    }

    /// Whether `device` is actively translated in strict IOMMU mode.
    pub fn translates_device(device: Address) -> bool {
        let state = STATE.lock();
        if state.mode != IommuMode::Strict || state.backend_kind() == BackendKind::None {
            return false;
        }
        state
            .domains
            .iter()
            .any(|d| d.members.contains(&device) && d.iova.is_some())
    }

    /// Map `pages` contiguous physical frames at `phys` into `device`'s IOMMU
    /// domain. Returns `Ok(None)` if no strict IOMMU domain covers `device`.
    pub fn map_dma(
        device: Address,
        phys: PhysAddr,
        pages: usize,
        constraints: DmaConstraints,
        access: DmaAccess,
    ) -> Result<Option<DmaMapping>, DmaError> {
        let mut state = STATE.lock();
        if state.mode != IommuMode::Strict || state.backend_kind() == BackendKind::None {
            return Ok(None);
        }

        let Some(domain_idx) = state
            .domains
            .iter()
            .position(|d| d.members.contains(&device))
        else {
            return Ok(None);
        };

        let (domain_id, unit_index, iova) = {
            let domain = &mut state.domains[domain_idx];
            let Some(allocator) = domain.iova.as_mut() else {
                return Ok(None);
            };
            let iova = allocator
                .alloc(pages, constraints)
                .ok_or(DmaError::OutOfMemory)?;
            (domain.id, domain.unit_index, iova)
        };

        let map_result = match &mut state.domains[domain_idx].table {
            DomainTable::Vtd(slpt) => slpt.map_pages(iova, phys.0, pages, access),
            DomainTable::AmdVi(pt) => pt.map_pages(iova, phys.0, pages, access),
            DomainTable::Passthrough => return Ok(None),
        };

        if let Err(error) = map_result {
            if let Some(allocator) = state.domains[domain_idx].iova.as_mut() {
                allocator.free(iova, pages);
            }
            crate::kerror!("iommu: map_dma({}) failed: {}", device, error);
            return Err(DmaError::OutOfMemory);
        }

        // Under VT-d Caching Mode (`CAP.CM == 1`), even non-present -> present
        // mappings require an IOTLB flush so QEMU/virtualized IOMMU drops negative cache entries.
        if let Backend::IntelVtd(ref vtd) = state.backend
            && vtd.units[unit_index].caps.caching_mode()
        {
            let _ = vtd.units[unit_index].invalidate_iotlb_pages(domain_id, iova, pages);
        }

        Ok(Some(DmaMapping {
            domain_id,
            iova,
            pages,
        }))
    }

    /// Unmap a previously mapped DMA region, invalidate the IOTLB, reclaim
    /// any now-empty page-table frames, and return the IOVA interval.
    pub fn unmap_dma(mapping: DmaMapping) {
        let freed_tables: Vec<PhysFrame> = {
            let mut state = STATE.lock();
            let Some(domain_idx) = state.domains.iter().position(|d| d.id == mapping.domain_id)
            else {
                return;
            };
            let unit_index = state.domains[domain_idx].unit_index;
            let freed = match &mut state.domains[domain_idx].table {
                DomainTable::Vtd(slpt) => slpt.unmap_pages(mapping.iova, mapping.pages),
                DomainTable::AmdVi(pt) => pt.unmap_pages(mapping.iova, mapping.pages),
                DomainTable::Passthrough => Vec::new(),
            };

            // Invalidate hardware IOTLB BEFORE releasing empty page-table frames
            // or handing back the IOVA range.
            match &mut state.backend {
                Backend::IntelVtd(vtd) => {
                    if let Err(error) = vtd.units[unit_index].invalidate_iotlb_pages(
                        mapping.domain_id,
                        mapping.iova,
                        mapping.pages,
                    ) {
                        crate::kerror!("iommu: vtd invalidate failed: {}", error);
                    }
                }
                Backend::AmdVi(amdvi) => {
                    if let Err(error) = amdvi.units[unit_index].invalidate_pages(
                        mapping.domain_id,
                        mapping.iova,
                        mapping.pages,
                    ) {
                        crate::kerror!("iommu: amdvi invalidate failed: {}", error);
                    }
                }
                Backend::None => {}
            }

            if let Some(allocator) = state.domains[domain_idx].iova.as_mut() {
                allocator.free(mapping.iova, mapping.pages);
            }
            freed
        };

        // Release pruned page-table frames outside the IOMMU lock.
        for frame in freed_tables {
            frame::release_contiguous(frame, AllocationOrder::ZERO);
        }
    }

    pub fn backend() -> BackendKind {
        STATE.lock().backend_kind()
    }

    pub fn mode() -> IommuMode {
        STATE.lock().mode
    }

    pub fn is_active() -> bool {
        let state = STATE.lock();
        state.backend_kind() != BackendKind::None && state.mode != IommuMode::Off
    }

    pub fn fault_count() -> u64 {
        FAULT_COUNT.load(Ordering::Relaxed)
    }

    pub fn recent_faults() -> Vec<FaultEvent> {
        FAULT_RING.lock().snapshot()
    }

    /// Synchronously drain any pending hardware fault registers / event logs.
    pub fn poll_faults() {
        let kind = backend();
        match kind {
            BackendKind::IntelVtd => super::vtd::poll_faults(),
            BackendKind::AmdVi => super::amdvi::poll_faults(),
            BackendKind::None => {}
        }
    }

    /// Boot banner summary string, or `None` if no IOMMU hardware is active.
    pub fn summary() -> Option<String> {
        let state = STATE.lock();
        match &state.backend {
            Backend::None => None,
            Backend::IntelVtd(vtd) => Some(alloc::format!(
                "Intel VT-d ({}, {} unit(s), {}-bit AW, {} domains)",
                state.mode.as_str(),
                vtd.units.len(),
                vtd.units[0].aw.bits(),
                state.domains.len()
            )),
            Backend::AmdVi(amdvi) => Some(alloc::format!(
                "AMD-Vi ({}, {} unit(s), 48-bit AW, {} domains)",
                state.mode.as_str(),
                amdvi.units.len(),
                state.domains.len()
            )),
        }
    }

    /// `/proc/iommu`: backend, policy mode, hardware units, domains, and faults.
    #[cfg(feature = "procfs")]
    pub fn proc_text() -> Vec<u8> {
        poll_faults();
        let mut text = String::new();
        let state = STATE.lock();
        let _ = writeln!(text, "backend: {}", state.backend_kind().as_str());
        let _ = writeln!(text, "mode: {}", state.mode.as_str());
        let _ = writeln!(text, "faults: {}", fault_count());

        match &state.backend {
            Backend::None => {}
            Backend::IntelVtd(vtd) => {
                for unit in &vtd.units {
                    let _ = writeln!(
                        text,
                        "unit {}: intel-vtd base={:#x} seg={} aw={}bit coherent={} cm={} pt={} irq={:?}",
                        unit.index,
                        unit.register_base,
                        unit.segment,
                        unit.aw.bits(),
                        unit.caps.coherent(),
                        unit.caps.caching_mode(),
                        unit.caps.pass_through(),
                        unit.fault_vector
                    );
                }
            }
            Backend::AmdVi(amdvi) => {
                for unit in &amdvi.units {
                    let _ = writeln!(
                        text,
                        "unit {}: amd-vi base={:#x} seg={} dev={} aw=48bit irq={:?}",
                        unit.index,
                        unit.ivhd.iommu_base,
                        unit.ivhd.segment,
                        Address::from_requester_id(unit.ivhd.device_id),
                        unit.event_vector
                    );
                }
            }
        }

        for domain in &state.domains {
            let _ = write!(
                text,
                "domain {}: unit={} pages={} reserved={} devs=",
                domain.id,
                domain.unit_index,
                domain.table.mapped_pages(),
                domain.reserved_regions
            );
            for (i, member) in domain.members.iter().enumerate() {
                if i > 0 {
                    text.push(',');
                }
                let _ = write!(text, "{member}");
            }
            if domain.requester_ids.len() > domain.members.len() {
                let _ = write!(text, " aliases=");
                let mut first = true;
                for &rid in &domain.requester_ids {
                    let addr = Address::from_requester_id(rid);
                    if !domain.members.contains(&addr) {
                        if !first {
                            text.push(',');
                        }
                        first = false;
                        let _ = write!(text, "{addr}");
                    }
                }
            }
            text.push('\n');
        }
        drop(state);

        let faults = recent_faults();
        for fault in faults {
            let _ = writeln!(
                text,
                "fault: unit={} dev={} {} iova={:#x} reason={:#x} ({})",
                fault.unit,
                Address::from_requester_id(fault.source_id),
                if fault.is_write { "WRITE" } else { "READ" },
                fault.address,
                fault.reason,
                fault.reason_str
            );
        }

        text.into_bytes()
    }
}

#[cfg(not(host_model))]
pub use kernel::*;
