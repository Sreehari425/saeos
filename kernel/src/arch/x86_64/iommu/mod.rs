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
        pub segment: u16,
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

    /// Opaque handle for an allocated Interrupt Remapping Table Entry.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct IrHandle {
        pub unit_index: u8,
        pub device_id: u16,
        pub index: u16,
    }

    /// Remapped MSI message fields returned by [`alloc_msi_irte`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RemappedMsi {
        pub address_low: u32,
        pub address_high: u32,
        pub data: u16,
        pub handle: IrHandle,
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
            let addr = Address::from_requester_id_in_segment(event.segment, event.source_id);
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

        fn mapped_2m_pages(&self) -> usize {
            match self {
                Self::Vtd(slpt) => slpt.mapped_2m_pages(),
                Self::AmdVi(pt) => pt.mapped_2m_pages(),
                Self::Passthrough => 0,
            }
        }

        fn mapped_1g_pages(&self) -> usize {
            match self {
                Self::Vtd(slpt) => slpt.mapped_1g_pages(),
                Self::AmdVi(pt) => pt.mapped_1g_pages(),
                Self::Passthrough => 0,
            }
        }
    }

    struct Domain {
        id: u16,
        segment: u16,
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

    fn parse_cmdline_intremap() -> bool {
        match crate::cmdline::params().get("saeos.iommu.intremap") {
            None | Some("on") | Some("1") | Some("true") => true,
            Some("off") | Some("0") | Some("false") | Some("disabled") => false,
            Some(other) => {
                crate::kwarn!("iommu: unknown saeos.iommu.intremap={:?}; using on", other);
                true
            }
        }
    }

    fn parse_cmdline_x2apic() -> bool {
        match crate::cmdline::params().get("saeos.x2apic") {
            None | Some("on") | Some("1") | Some("true") => true,
            Some("off") | Some("0") | Some("false") | Some("disabled") => false,
            Some(other) => {
                crate::kwarn!("iommu: unknown saeos.x2apic={:?}; using on", other);
                true
            }
        }
    }

    /// Discover firmware IOMMU tables (`DMAR` / `IVRS`), build PCI isolation
    /// groups, and activate DMA remapping (and Interrupt Remapping / x2APIC
    /// if supported) before PCI drivers probe.
    pub fn init(rsdp_addr: Option<u64>, devices: &[PciDevice]) {
        let mode = parse_cmdline_mode();
        let intremap_requested = parse_cmdline_intremap();
        let x2apic_requested = parse_cmdline_x2apic();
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
                    match VtdBackend::init(
                        &table,
                        devices,
                        &groups,
                        mode,
                        intremap_requested,
                        x2apic_requested,
                    ) {
                        Ok((backend, group_tables)) => {
                            let domains = build_vtd_domains(&backend, &groups, group_tables, mode);
                            let unit_count = backend.units.len();
                            let aw = backend.units[0].aw.bits();
                            let qi = backend.qi_enabled();
                            let ir = backend.ir_enabled();
                            let x2apic = backend.x2apic_enabled();
                            let domain_count = domains.len();
                            state.backend = Backend::IntelVtd(backend);
                            state.domains = domains;
                            crate::kinfo!(
                                "iommu: intel-vtd active (mode={}, qi={}, ir={}, x2apic={}, {} unit(s), {}-bit AW, {} domains)",
                                mode.as_str(),
                                if qi { "on" } else { "off" },
                                if ir { "on" } else { "off" },
                                if x2apic { "on" } else { "off" },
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
                    match AmdViBackend::init(
                        &table,
                        devices,
                        &groups,
                        mode,
                        intremap_requested,
                        x2apic_requested,
                    ) {
                        Ok((backend, group_tables)) => {
                            let domains =
                                build_amdvi_domains(&backend, &groups, group_tables, mode);
                            let unit_count = backend.units.len();
                            let ir = backend.ir_enabled();
                            let x2apic = backend.x2apic_enabled();
                            let domain_count = domains.len();
                            state.backend = Backend::AmdVi(backend);
                            state.domains = domains;
                            crate::kinfo!(
                                "iommu: amd-vi active (mode={}, ir={}, x2apic={}, {} unit(s), 48-bit AW, {} domains)",
                                mode.as_str(),
                                if ir { "on" } else { "off" },
                                if x2apic { "on" } else { "off" },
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
                        hints.push(AliasHint {
                            segment: ivhd.segment,
                            dev_id,
                            alias_id,
                        });
                    }
                    IvhdDeviceEntry::AliasRange {
                        start,
                        end,
                        alias_id,
                    } => {
                        for dev_id in start..=end {
                            hints.push(AliasHint {
                                segment: ivhd.segment,
                                dev_id,
                                alias_id,
                            });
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
            let rmrr_ranges = backend.rmrr_ranges_for(group.segment, &group.requester_ids);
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
                segment: group.segment,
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
                segment: group.segment,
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
    /// domain. Automatically promotes 1 GiB-aligned spans (`>= 262_144` pages)
    /// and 2 MiB-aligned spans (`>= 512` pages) to huge I/O pages when hardware
    /// supports them. Returns `Ok(None)` if no strict IOMMU domain covers
    /// `device`.
    pub fn map_dma(
        device: Address,
        phys: PhysAddr,
        pages: usize,
        constraints: DmaConstraints,
        access: DmaAccess,
    ) -> Result<Option<DmaMapping>, DmaError> {
        const PAGE_2M: u64 = 2 * 1024 * 1024;
        const PAGES_PER_2M: usize = 512;
        const PAGE_1G: u64 = 1024 * 1024 * 1024;
        const PAGES_PER_1G: usize = 262_144;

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

        let unit_index = state.domains[domain_idx].unit_index;
        let (allow_1g, allow_2m) = match &state.backend {
            Backend::IntelVtd(vtd) => (
                vtd.units[unit_index].caps.supports_1g_pages(),
                vtd.units[unit_index].caps.supports_2m_pages(),
            ),
            Backend::AmdVi(_) => (true, true),
            Backend::None => (false, false),
        };

        let mut effective_constraints = constraints;
        if allow_1g
            && pages >= PAGES_PER_1G
            && phys.0.is_multiple_of(PAGE_1G)
            && constraints.boundary.is_none_or(|b| b >= PAGE_1G)
        {
            effective_constraints.alignment = effective_constraints.alignment.max(PAGE_1G);
        } else if allow_2m
            && pages >= PAGES_PER_2M
            && phys.0.is_multiple_of(PAGE_2M)
            && constraints.boundary.is_none_or(|b| b >= PAGE_2M)
        {
            effective_constraints.alignment = effective_constraints.alignment.max(PAGE_2M);
        }

        let (domain_id, iova) = {
            let domain = &mut state.domains[domain_idx];
            let Some(allocator) = domain.iova.as_mut() else {
                return Ok(None);
            };
            let iova = allocator
                .alloc(pages, effective_constraints)
                .ok_or(DmaError::OutOfMemory)?;
            (domain.id, iova)
        };

        let map_result = match &mut state.domains[domain_idx].table {
            DomainTable::Vtd(slpt) => {
                slpt.map_pages(iova, phys.0, pages, access, allow_1g, allow_2m)
            }
            DomainTable::AmdVi(pt) => pt.map_pages(iova, phys.0, pages, access, allow_1g, allow_2m),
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
        if let Backend::IntelVtd(ref mut vtd) = state.backend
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

    /// Map arbitrary non-contiguous 4 KiB physical `frames` into a single
    /// contiguous IOVA window in `device`'s IOMMU domain. Returns `Ok(None)`
    /// if no strict IOMMU domain covers `device`.
    pub fn map_dma_scatter(
        device: Address,
        frames: &[PhysFrame],
        constraints: DmaConstraints,
        access: DmaAccess,
    ) -> Result<Option<DmaMapping>, DmaError> {
        let pages = frames.len();
        if pages == 0 {
            return Err(DmaError::TooLarge);
        }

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
            DomainTable::Vtd(slpt) => slpt.map_scatter(iova, frames, access),
            DomainTable::AmdVi(pt) => pt.map_scatter(iova, frames, access),
            DomainTable::Passthrough => return Ok(None),
        };

        if let Err(error) = map_result {
            if let Some(allocator) = state.domains[domain_idx].iova.as_mut() {
                allocator.free(iova, pages);
            }
            crate::kerror!("iommu: map_dma_scatter({}) failed: {}", device, error);
            return Err(DmaError::OutOfMemory);
        }

        if let Backend::IntelVtd(ref mut vtd) = state.backend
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

    /// Allocate an Interrupt Remapping entry for PCI `device` targeting
    /// `(dest_apic_id, vector)`. Returns `None` if Interrupt Remapping is not active.
    pub fn alloc_msi_irte(device: Address, dest_apic_id: u32, vector: u8) -> Option<RemappedMsi> {
        let mut state = STATE.lock();
        match &mut state.backend {
            Backend::IntelVtd(vtd) => vtd.alloc_msi_irte(device, dest_apic_id, vector),
            Backend::AmdVi(amdvi) => amdvi.alloc_msi_irte(device, dest_apic_id, vector),
            Backend::None => None,
        }
    }

    /// Allocate an Interrupt Remapping entry for an ACPI-declared MSI-capable
    /// HPET (`DMAR` `SCOPE_MSI_CAPABLE_HPET` or `IVRS` `Special { variety: 2 }`).
    pub fn alloc_hpet_irte(hpet_id: u8, dest_apic_id: u32, vector: u8) -> Option<RemappedMsi> {
        let mut state = STATE.lock();
        match &mut state.backend {
            Backend::IntelVtd(vtd) => vtd.alloc_hpet_irte(hpet_id, dest_apic_id, vector),
            Backend::AmdVi(amdvi) => amdvi.alloc_hpet_irte(hpet_id, dest_apic_id, vector),
            Backend::None => None,
        }
    }

    /// Release a previously allocated PCI MSI Interrupt Remapping entry.
    pub fn free_irte(handle: IrHandle) {
        let mut state = STATE.lock();
        match &mut state.backend {
            Backend::IntelVtd(vtd) => vtd.free_irte(handle),
            Backend::AmdVi(amdvi) => amdvi.free_irte(handle),
            Backend::None => {}
        }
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

    pub fn queued_invalidation_enabled() -> bool {
        let state = STATE.lock();
        match &state.backend {
            Backend::IntelVtd(vtd) => vtd.qi_enabled(),
            Backend::AmdVi(_) | Backend::None => false,
        }
    }

    pub fn intremap_enabled() -> bool {
        let state = STATE.lock();
        match &state.backend {
            Backend::IntelVtd(vtd) => vtd.ir_enabled(),
            Backend::AmdVi(amdvi) => amdvi.ir_enabled(),
            Backend::None => false,
        }
    }

    pub fn x2apic_enabled() -> bool {
        let state = STATE.lock();
        match &state.backend {
            Backend::IntelVtd(vtd) => vtd.x2apic_enabled(),
            Backend::AmdVi(amdvi) => amdvi.x2apic_enabled(),
            Backend::None => false,
        }
    }

    pub fn irte_count() -> usize {
        let state = STATE.lock();
        match &state.backend {
            Backend::IntelVtd(vtd) => vtd.irte_count(),
            Backend::AmdVi(amdvi) => amdvi.irte_count(),
            Backend::None => 0,
        }
    }

    pub fn hpet_count() -> usize {
        let state = STATE.lock();
        match &state.backend {
            Backend::IntelVtd(vtd) => vtd.hpet_count(),
            Backend::AmdVi(amdvi) => amdvi.hpet_count(),
            Backend::None => 0,
        }
    }

    pub fn mapped_2m_pages() -> usize {
        let state = STATE.lock();
        state
            .domains
            .iter()
            .map(|d| d.table.mapped_2m_pages())
            .sum()
    }

    pub fn mapped_1g_pages() -> usize {
        let state = STATE.lock();
        state
            .domains
            .iter()
            .map(|d| d.table.mapped_1g_pages())
            .sum()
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
                "Intel VT-d ({}, qi={}, ir={}, x2apic={}, {} unit(s), {}-bit AW, {} domains)",
                state.mode.as_str(),
                if vtd.qi_enabled() { "on" } else { "off" },
                if vtd.ir_enabled() { "on" } else { "off" },
                if vtd.x2apic_enabled() { "on" } else { "off" },
                vtd.units.len(),
                vtd.units[0].aw.bits(),
                state.domains.len()
            )),
            Backend::AmdVi(amdvi) => Some(alloc::format!(
                "AMD-Vi ({}, ir={}, x2apic={}, {} unit(s), 48-bit AW, {} domains)",
                state.mode.as_str(),
                if amdvi.ir_enabled() { "on" } else { "off" },
                if amdvi.x2apic_enabled() { "on" } else { "off" },
                amdvi.units.len(),
                state.domains.len()
            )),
        }
    }

    /// `/proc/iommu`: backend, policy mode, QI/IR/x2APIC state, hardware units, domains, and faults.
    #[cfg(feature = "procfs")]
    pub fn proc_text() -> Vec<u8> {
        poll_faults();
        let mut text = String::new();
        let state = STATE.lock();
        let qi = match &state.backend {
            Backend::IntelVtd(vtd) => vtd.qi_enabled(),
            _ => false,
        };
        let (ir, x2apic, irtes, hpets) = match &state.backend {
            Backend::IntelVtd(vtd) => (
                vtd.ir_enabled(),
                vtd.x2apic_enabled(),
                vtd.irte_count(),
                vtd.hpet_count(),
            ),
            Backend::AmdVi(amdvi) => (
                amdvi.ir_enabled(),
                amdvi.x2apic_enabled(),
                amdvi.irte_count(),
                amdvi.hpet_count(),
            ),
            Backend::None => (false, false, 0, 0),
        };
        let huge_2m: usize = state
            .domains
            .iter()
            .map(|d| d.table.mapped_2m_pages())
            .sum();
        let huge_1g: usize = state
            .domains
            .iter()
            .map(|d| d.table.mapped_1g_pages())
            .sum();

        let _ = writeln!(text, "backend: {}", state.backend_kind().as_str());
        let _ = writeln!(text, "mode: {}", state.mode.as_str());
        let _ = writeln!(
            text,
            "queued_invalidation: {}",
            if qi { "on" } else { "off" }
        );
        let _ = writeln!(text, "intremap: {}", if ir { "on" } else { "off" });
        let _ = writeln!(text, "x2apic: {}", if x2apic { "on" } else { "off" });
        let _ = writeln!(text, "irtes: {}", irtes);
        let _ = writeln!(text, "hpets: {}", hpets);
        let _ = writeln!(text, "mapped_2m_pages: {}", huge_2m);
        let _ = writeln!(text, "mapped_1g_pages: {}", huge_1g);
        let _ = writeln!(text, "faults: {}", fault_count());

        match &state.backend {
            Backend::None => {}
            Backend::IntelVtd(vtd) => {
                for unit in &vtd.units {
                    let _ = writeln!(
                        text,
                        "unit {}: intel-vtd base={:#x} seg={} aw={}bit coherent={} cm={} pt={} qi={} ir={} x2apic={} 2m={} 1g={} irq={:?}",
                        unit.index,
                        unit.register_base,
                        unit.segment,
                        unit.aw.bits(),
                        unit.caps.coherent(),
                        unit.caps.caching_mode(),
                        unit.caps.pass_through(),
                        unit.qi_enabled(),
                        unit.ir_enabled(),
                        unit.x2apic_enabled(),
                        unit.caps.supports_2m_pages(),
                        unit.caps.supports_1g_pages(),
                        unit.fault_vector
                    );
                }
            }
            Backend::AmdVi(amdvi) => {
                for unit in &amdvi.units {
                    let _ = writeln!(
                        text,
                        "unit {}: amd-vi base={:#x} seg={} dev={} aw=48bit efr={:#x} ir={} x2apic={} irq={:?}",
                        unit.index,
                        unit.ivhd.iommu_base,
                        unit.ivhd.segment,
                        Address::from_requester_id_in_segment(
                            unit.ivhd.segment,
                            unit.ivhd.device_id
                        ),
                        unit.efr,
                        unit.ir_enabled,
                        unit.x2apic_mode,
                        unit.event_vector
                    );
                }
            }
        }

        for domain in &state.domains {
            let _ = write!(
                text,
                "domain {}: seg={} unit={} pages={} pages_2m={} pages_1g={} reserved={} devs=",
                domain.id,
                domain.segment,
                domain.unit_index,
                domain.table.mapped_pages(),
                domain.table.mapped_2m_pages(),
                domain.table.mapped_1g_pages(),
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
                    let addr = Address::from_requester_id_in_segment(domain.segment, rid);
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
                Address::from_requester_id_in_segment(fault.segment, fault.source_id),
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
