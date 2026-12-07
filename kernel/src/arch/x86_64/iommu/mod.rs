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
pub mod vfio_map;
pub mod vtd_tables;

#[cfg(not(host_model))]
mod amdvi;
#[cfg(not(host_model))]
mod vtd;

#[cfg(not(host_model))]
mod kernel {
    use super::amdvi::{AmdGroupTable, AmdPageTable, AmdViBackend, AmdViUnit};
    use super::dmar;
    use super::group::{AliasHint, IommuGroup, build_groups};
    use super::iova::IovaAllocator;
    use super::ivrs::{self, Ivhd, IvhdDeviceEntry};
    use super::vfio_map::{
        VfioDomainIdPool, VfioFaultRecord, VfioMapError, VfioRegion, VfioRegionTable,
    };
    use super::vtd::{Slpt, VtdBackend, VtdGroupTable, VtdUnit};
    use crate::arch::x86_64::{acpi, interrupt_controller};
    use crate::drivers::pci::{config::Address, device::PciDevice};
    use crate::fs::Errno;
    pub use crate::mm::dma::DmaAccess;
    use crate::mm::dma::{DmaConstraints, DmaError};
    use crate::mm::frame::{self, AllocationOrder, PhysAddr, PhysFrame};
    use crate::sync::IrqSpinMutex;
    use alloc::boxed::Box;
    use alloc::string::String;
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::fmt::Write;
    use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};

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
        /// False for non-device-scoped IOMMU events (e.g. AMD-Vi command-buffer
        /// errors `0x05`/`0x06` whose low word is a command address, not a BDF).
        pub device_scoped: bool,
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

    /// Record a drained hardware fault event. Returns `true` if a live VFIO
    /// domain was matched and quarantined (caller wakes `IO_WAIT` once outside
    /// any fault-unit lock).
    pub(super) fn record_fault(event: FaultEvent) -> bool {
        let count = FAULT_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        FAULT_RING.lock().push(event);
        let wake_vfio = if event.device_scoped {
            let domains = VFIO_DOMAINS.lock();
            let mut matched = false;
            for domain in domains.iter() {
                if domain.active.load(Ordering::Acquire)
                    && domain.segment == event.segment
                    && domain.requester_ids.contains(&event.source_id)
                {
                    domain.quarantined.store(true, Ordering::Release);
                    domain.inner.lock().regions.record_fault(VfioFaultRecord {
                        address: event.address,
                        source_id: event.source_id,
                        reason: event.reason,
                        is_write: event.is_write,
                    });
                    matched = true;
                }
            }
            matched
        } else {
            false
        };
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
        wake_vfio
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

    struct DomainInner {
        iova: Option<IovaAllocator>,
        table: DomainTable,
    }

    struct Domain {
        id: u16,
        segment: u16,
        unit_index: usize,
        allow_1g: bool,
        allow_2m: bool,
        caching_mode: bool,
        members: Vec<Address>,
        requester_ids: Vec<u16>,
        /// `(rid, mip_or_max_pend)` for PCIe ATS-enabled endpoints in this domain.
        ats_rids: Vec<(u16, u8)>,
        reserved_regions: usize,
        reserved_ranges: Vec<(u64, u64)>,
        /// Per-domain lock (`Rank::IommuDomain`): protects `iova` and `table`.
        inner: IrqSpinMutex<DomainInner>,
    }

    struct VfioDomainInner {
        regions: VfioRegionTable,
        table: Option<DomainTable>,
    }

    struct VfioDomain {
        domain_id: u16,
        group_id: u16,
        segment: u16,
        unit_index: usize,
        aw_bits: u8,
        allow_1g: bool,
        allow_2m: bool,
        caching_mode: bool,
        members: Vec<Address>,
        requester_ids: Vec<u16>,
        ats_rids: Vec<(u16, u8)>,
        /// Set once hardware rebind onto this domain has completed so pre-bind
        /// faults cannot falsely quarantine a domain under construction.
        active: AtomicBool,
        /// Lock-free mirror of `inner.regions.is_quarantined()` for `poll_events`
        /// and `read_stream` under `wait_io` (`IF=0`).
        quarantined: AtomicBool,
        inner: IrqSpinMutex<VfioDomainInner>,
    }

    /// Active explicit-IOVA VFIO domain bound to an entire IOMMU group.
    pub struct VfioDomainHandle {
        domain: Arc<VfioDomain>,
    }

    impl VfioDomainHandle {
        pub fn domain_id(&self) -> u16 {
            self.domain.domain_id
        }

        pub fn group_id(&self) -> u16 {
            self.domain.group_id
        }

        pub fn aw_bits(&self) -> u8 {
            self.domain.aw_bits
        }

        pub fn members(&self) -> &[Address] {
            &self.domain.members
        }

        /// Lock-free quarantine check safe under `wait_io` (`IF=0`).
        pub fn is_quarantined(&self) -> bool {
            self.domain.quarantined.load(Ordering::Acquire)
        }
    }

    /// Hardware capabilities summary returned to `/dev/vfio` (`VFIO_GET_INFO`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct VfioInfo {
        pub backend: BackendKind,
        pub mode: IommuMode,
        pub aw_bits: u8,
        pub allow_2m: bool,
        pub allow_1g: bool,
        pub ir_enabled: bool,
        pub ats_enabled: bool,
    }

    /// Snapshot of a VFIO domain's DMA fault and quarantine state.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct VfioFaultStatus {
        pub quarantined: bool,
        pub fault_count: u64,
        pub last_fault: Option<VfioFaultRecord>,
    }

    /// Registry of live dynamic VFIO domains (used for uniqueness and fault routing).
    static VFIO_DOMAINS: IrqSpinMutex<Vec<Arc<VfioDomain>>> = IrqSpinMutex::new(Vec::new());
    /// Dynamic domain ID allocator pool.
    static VFIO_DOMAIN_IDS: IrqSpinMutex<VfioDomainIdPool> =
        IrqSpinMutex::new(VfioDomainIdPool::new());

    struct VtdUnitRoute {
        segment: u16,
        include_pci_all: bool,
        explicit_bdfs: Vec<u16>,
    }

    enum BackendUnits {
        None,
        IntelVtd {
            units: Vec<IrqSpinMutex<VtdUnit>>,
            routes: Vec<VtdUnitRoute>,
            aw_bits: u8,
        },
        AmdVi {
            units: Vec<IrqSpinMutex<AmdViUnit>>,
            ivhds: Vec<Ivhd>,
        },
    }

    impl BackendUnits {
        fn find_vtd_unit(routes: &[VtdUnitRoute], segment: u16, rid: u16) -> Option<usize> {
            for (idx, route) in routes.iter().enumerate() {
                if route.segment == segment
                    && !route.include_pci_all
                    && route.explicit_bdfs.contains(&rid)
                {
                    return Some(idx);
                }
            }
            routes
                .iter()
                .position(|route| route.segment == segment && route.include_pci_all)
        }

        fn find_amdvi_unit(ivhds: &[Ivhd], segment: u16, rid: u16) -> Option<usize> {
            for (idx, ivhd) in ivhds.iter().enumerate() {
                if ivhd.segment == segment && ivhd.covers(rid) {
                    return Some(idx);
                }
            }
            ivhds.iter().position(|ivhd| ivhd.segment == segment)
        }
    }

    /// Immutable-after-boot IOMMU topology and per-domain / per-unit locks.
    /// Published once by `iommu::init()` via [`RUNTIME`] (`Release`/`Acquire`).
    struct IommuRuntime {
        mode: IommuMode,
        backend_kind: BackendKind,
        qi_enabled: bool,
        ir_enabled: bool,
        x2apic_enabled: bool,
        hpet_count: usize,
        ats_devices: usize,
        units: BackendUnits,
        domains: Vec<Domain>,
        ats_invalidations: AtomicU64,
    }

    static RUNTIME: AtomicPtr<IommuRuntime> = AtomicPtr::new(core::ptr::null_mut());

    #[inline]
    fn runtime() -> Option<&'static IommuRuntime> {
        let ptr = RUNTIME.load(Ordering::Acquire);
        (!ptr.is_null()).then(|| unsafe { &*ptr })
    }

    fn publish_runtime(rt: IommuRuntime) {
        let ptr = Box::into_raw(Box::new(rt));
        RUNTIME.store(ptr, Ordering::Release);
    }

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

    fn parse_cmdline_ats() -> bool {
        match crate::cmdline::params().get("saeos.iommu.ats") {
            None | Some("on") | Some("1") | Some("true") => true,
            Some("off") | Some("0") | Some("false") | Some("disabled") => false,
            Some(other) => {
                crate::kwarn!("iommu: unknown saeos.iommu.ats={:?}; using on", other);
                true
            }
        }
    }

    /// Discover firmware IOMMU tables (`DMAR` / `IVRS`), build PCI isolation
    /// groups, and activate DMA remapping (and Interrupt Remapping / x2APIC /
    /// PCIe ATS if supported) before PCI drivers probe.
    pub fn init(rsdp_addr: Option<u64>, devices: &[PciDevice]) {
        let mode = parse_cmdline_mode();
        let intremap_requested = parse_cmdline_intremap();
        let x2apic_requested = parse_cmdline_x2apic();
        let ats_requested = parse_cmdline_ats();

        if mode == IommuMode::Off {
            publish_runtime(IommuRuntime {
                mode,
                backend_kind: BackendKind::None,
                qi_enabled: false,
                ir_enabled: false,
                x2apic_enabled: false,
                hpet_count: 0,
                ats_devices: 0,
                units: BackendUnits::None,
                domains: Vec::new(),
                ats_invalidations: AtomicU64::new(0),
            });
            crate::kinfo!("iommu: disabled via saeos.iommu=off");
            return;
        }
        let Some(rsdp) = rsdp_addr else {
            publish_runtime(IommuRuntime {
                mode,
                backend_kind: BackendKind::None,
                qi_enabled: false,
                ir_enabled: false,
                x2apic_enabled: false,
                hpet_count: 0,
                ats_devices: 0,
                units: BackendUnits::None,
                domains: Vec::new(),
                ats_invalidations: AtomicU64::new(0),
            });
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
                        ats_requested,
                    ) {
                        Ok((backend, group_tables)) => {
                            let domains = build_vtd_domains(&backend, &groups, group_tables, mode);
                            let unit_count = backend.units.len();
                            let aw = backend
                                .units
                                .iter()
                                .map(|u| u.aw.bits())
                                .min()
                                .unwrap_or(39);
                            let qi = backend.qi_enabled();
                            let ir = backend.ir_enabled();
                            let x2apic = backend.x2apic_enabled();
                            let hpet_count = backend.hpet_count();
                            let ats_devices: usize = domains.iter().map(|d| d.ats_rids.len()).sum();
                            let domain_count = domains.len();
                            let routes: Vec<VtdUnitRoute> = backend
                                .units
                                .iter()
                                .map(|u| VtdUnitRoute {
                                    segment: u.segment,
                                    include_pci_all: u.include_pci_all,
                                    explicit_bdfs: u.explicit_bdfs.clone(),
                                })
                                .collect();
                            let units: Vec<IrqSpinMutex<VtdUnit>> =
                                backend.units.into_iter().map(IrqSpinMutex::new).collect();
                            publish_runtime(IommuRuntime {
                                mode,
                                backend_kind: BackendKind::IntelVtd,
                                qi_enabled: qi,
                                ir_enabled: ir,
                                x2apic_enabled: x2apic,
                                hpet_count,
                                ats_devices,
                                units: BackendUnits::IntelVtd {
                                    units,
                                    routes,
                                    aw_bits: aw,
                                },
                                domains,
                                ats_invalidations: AtomicU64::new(0),
                            });
                            crate::kinfo!(
                                "iommu: intel-vtd active (mode={}, qi={}, ir={}, x2apic={}, ats={}, {} unit(s), {}-bit AW, {} domains)",
                                mode.as_str(),
                                if qi { "on" } else { "off" },
                                if ir { "on" } else { "off" },
                                if x2apic { "on" } else { "off" },
                                ats_devices,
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
                        ats_requested,
                    ) {
                        Ok((backend, group_tables)) => {
                            let domains =
                                build_amdvi_domains(&backend, &groups, group_tables, mode);
                            let unit_count = backend.units.len();
                            let ir = backend.ir_enabled();
                            let x2apic = backend.x2apic_enabled();
                            let hpet_count = backend.hpet_count();
                            let ats_devices: usize = domains.iter().map(|d| d.ats_rids.len()).sum();
                            let domain_count = domains.len();
                            let ivhds: Vec<Ivhd> =
                                backend.units.iter().map(|u| u.ivhd.clone()).collect();
                            let units: Vec<IrqSpinMutex<AmdViUnit>> =
                                backend.units.into_iter().map(IrqSpinMutex::new).collect();
                            publish_runtime(IommuRuntime {
                                mode,
                                backend_kind: BackendKind::AmdVi,
                                qi_enabled: false,
                                ir_enabled: ir,
                                x2apic_enabled: x2apic,
                                hpet_count,
                                ats_devices,
                                units: BackendUnits::AmdVi { units, ivhds },
                                domains,
                                ats_invalidations: AtomicU64::new(0),
                            });
                            crate::kinfo!(
                                "iommu: amd-vi active (mode={}, ir={}, x2apic={}, ats={}, {} unit(s), 48-bit AW, {} domains)",
                                mode.as_str(),
                                if ir { "on" } else { "off" },
                                if x2apic { "on" } else { "off" },
                                ats_devices,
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

        publish_runtime(IommuRuntime {
            mode,
            backend_kind: BackendKind::None,
            qi_enabled: false,
            ir_enabled: false,
            x2apic_enabled: false,
            hpet_count: 0,
            ats_devices: 0,
            units: BackendUnits::None,
            domains: Vec::new(),
            ats_invalidations: AtomicU64::new(0),
        });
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
        group_tables: Vec<VtdGroupTable>,
        mode: IommuMode,
    ) -> Vec<Domain> {
        let mut domains = Vec::with_capacity(group_tables.len());
        for (group_id, unit_index, slpt, ats_rids) in group_tables {
            let Some(group) = groups.iter().find(|g| g.id == group_id) else {
                continue;
            };
            let rmrr_ranges = backend.rmrr_ranges_for(group.segment, &group.requester_ids);
            let reserved_regions = rmrr_ranges.len();
            let unit = &backend.units[unit_index];
            let (iova, table) = match (mode, slpt) {
                (IommuMode::Strict, Some(slpt)) => {
                    let mut alloc = IovaAllocator::new(unit.aw.bits());
                    for &(start, end) in &rmrr_ranges {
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
                allow_1g: unit.caps.supports_1g_pages(),
                allow_2m: unit.caps.supports_2m_pages(),
                caching_mode: unit.caps.caching_mode(),
                members: group.members.clone(),
                requester_ids: group.requester_ids.clone(),
                ats_rids,
                reserved_regions,
                reserved_ranges: rmrr_ranges,
                inner: IrqSpinMutex::new(DomainInner { iova, table }),
            });
        }
        domains
    }

    fn build_amdvi_domains(
        backend: &AmdViBackend,
        groups: &[IommuGroup],
        group_tables: Vec<AmdGroupTable>,
        mode: IommuMode,
    ) -> Vec<Domain> {
        let mut domains = Vec::with_capacity(group_tables.len());
        for (group_id, unit_index, pt, ats_rids) in group_tables {
            let Some(group) = groups.iter().find(|g| g.id == group_id) else {
                continue;
            };
            let ivmd_ranges = backend.ivmd_ranges_for(&group.requester_ids);
            let reserved_regions = ivmd_ranges.len();
            let (iova, table) = match (mode, pt) {
                (IommuMode::Strict, Some(pt)) => {
                    let mut alloc = IovaAllocator::new(48);
                    for &(start, end) in &ivmd_ranges {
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
                allow_1g: true,
                allow_2m: true,
                caching_mode: false,
                members: group.members.clone(),
                requester_ids: group.requester_ids.clone(),
                ats_rids,
                reserved_regions,
                reserved_ranges: ivmd_ranges,
                inner: IrqSpinMutex::new(DomainInner { iova, table }),
            });
        }
        domains
    }

    /// Whether `device` is actively translated in strict IOMMU mode.
    pub fn translates_device(device: Address) -> bool {
        let Some(rt) = runtime() else {
            return false;
        };
        if rt.mode != IommuMode::Strict || rt.backend_kind == BackendKind::None {
            return false;
        }
        rt.domains
            .iter()
            .find(|d| d.members.contains(&device))
            .is_some_and(|d| d.inner.lock().iova.is_some())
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

        let Some(rt) = runtime() else {
            return Ok(None);
        };
        if rt.mode != IommuMode::Strict || rt.backend_kind == BackendKind::None {
            return Ok(None);
        }

        let Some(domain) = rt.domains.iter().find(|d| d.members.contains(&device)) else {
            return Ok(None);
        };

        let mut effective_constraints = constraints;
        if domain.allow_1g
            && pages >= PAGES_PER_1G
            && phys.0.is_multiple_of(PAGE_1G)
            && constraints.boundary.is_none_or(|b| b >= PAGE_1G)
        {
            effective_constraints.alignment = effective_constraints.alignment.max(PAGE_1G);
        } else if domain.allow_2m
            && pages >= PAGES_PER_2M
            && phys.0.is_multiple_of(PAGE_2M)
            && constraints.boundary.is_none_or(|b| b >= PAGE_2M)
        {
            effective_constraints.alignment = effective_constraints.alignment.max(PAGE_2M);
        }

        // Lock order: `IommuDomain` -> (`Heap` / `PhysicalAllocator`) -> `IommuUnit` (leaf).
        let mut inner = domain.inner.lock();
        let Some(allocator) = inner.iova.as_mut() else {
            return Ok(None);
        };
        let iova = allocator
            .alloc(pages, effective_constraints)
            .ok_or(DmaError::OutOfMemory)?;

        let map_result = match &mut inner.table {
            DomainTable::Vtd(slpt) => slpt.map_pages(
                iova,
                phys.0,
                pages,
                access,
                domain.allow_1g,
                domain.allow_2m,
            ),
            DomainTable::AmdVi(pt) => pt.map_pages(
                iova,
                phys.0,
                pages,
                access,
                domain.allow_1g,
                domain.allow_2m,
            ),
            DomainTable::Passthrough => return Ok(None),
        };

        if let Err(error) = map_result {
            if let Some(allocator) = inner.iova.as_mut() {
                allocator.free(iova, pages);
            }
            drop(inner);
            crate::kerror!("iommu: map_dma({}) failed: {}", device, error);
            return Err(DmaError::OutOfMemory);
        }

        // Under VT-d Caching Mode (`CAP.CM == 1`), even non-present -> present
        // mappings require an IOTLB flush so QEMU/virtualized IOMMU drops negative cache entries.
        if domain.caching_mode
            && let BackendUnits::IntelVtd { units, .. } = &rt.units
        {
            let _ = units[domain.unit_index]
                .lock()
                .invalidate_iotlb_pages(domain.id, iova, pages);
        }

        Ok(Some(DmaMapping {
            domain_id: domain.id,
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

        let Some(rt) = runtime() else {
            return Ok(None);
        };
        if rt.mode != IommuMode::Strict || rt.backend_kind == BackendKind::None {
            return Ok(None);
        }

        let Some(domain) = rt.domains.iter().find(|d| d.members.contains(&device)) else {
            return Ok(None);
        };

        let mut inner = domain.inner.lock();
        let Some(allocator) = inner.iova.as_mut() else {
            return Ok(None);
        };
        let iova = allocator
            .alloc(pages, constraints)
            .ok_or(DmaError::OutOfMemory)?;

        let map_result = match &mut inner.table {
            DomainTable::Vtd(slpt) => slpt.map_scatter(iova, frames, access),
            DomainTable::AmdVi(pt) => pt.map_scatter(iova, frames, access),
            DomainTable::Passthrough => return Ok(None),
        };

        if let Err(error) = map_result {
            if let Some(allocator) = inner.iova.as_mut() {
                allocator.free(iova, pages);
            }
            drop(inner);
            crate::kerror!("iommu: map_dma_scatter({}) failed: {}", device, error);
            return Err(DmaError::OutOfMemory);
        }

        if domain.caching_mode
            && let BackendUnits::IntelVtd { units, .. } = &rt.units
        {
            let _ = units[domain.unit_index]
                .lock()
                .invalidate_iotlb_pages(domain.id, iova, pages);
        }

        Ok(Some(DmaMapping {
            domain_id: domain.id,
            iova,
            pages,
        }))
    }

    /// Allocate an Interrupt Remapping entry for PCI `device` targeting
    /// `(dest_apic_id, vector)`. Returns `None` if Interrupt Remapping is not active.
    pub fn alloc_msi_irte(device: Address, dest_apic_id: u32, vector: u8) -> Option<RemappedMsi> {
        let rt = runtime()?;
        let rid = device.requester_id();
        match &rt.units {
            BackendUnits::IntelVtd { units, routes, .. } => {
                let unit_idx = BackendUnits::find_vtd_unit(routes, device.segment, rid)?;
                units[unit_idx]
                    .lock()
                    .alloc_msi_irte(rid, dest_apic_id, vector)
            }
            BackendUnits::AmdVi { units, ivhds } => {
                let unit_idx = BackendUnits::find_amdvi_unit(ivhds, device.segment, rid)?;
                units[unit_idx]
                    .lock()
                    .alloc_msi_irte(rid, dest_apic_id, vector)
            }
            BackendUnits::None => None,
        }
    }

    /// Allocate an Interrupt Remapping entry for an ACPI-declared MSI-capable
    /// HPET (`DMAR` `SCOPE_MSI_CAPABLE_HPET` or `IVRS` `Special { variety: 2 }`).
    pub fn alloc_hpet_irte(hpet_id: u8, dest_apic_id: u32, vector: u8) -> Option<RemappedMsi> {
        let rt = runtime()?;
        match &rt.units {
            BackendUnits::IntelVtd { units, .. } => {
                for unit in units {
                    if let Some(msg) = unit.lock().alloc_hpet_irte(hpet_id, dest_apic_id, vector) {
                        return Some(msg);
                    }
                }
                None
            }
            BackendUnits::AmdVi { units, .. } => {
                for unit in units {
                    if let Some(msg) = unit.lock().alloc_hpet_irte(hpet_id, dest_apic_id, vector) {
                        return Some(msg);
                    }
                }
                None
            }
            BackendUnits::None => None,
        }
    }

    /// Live-retarget an active MSI/MSI-X/HPET Interrupt Remapping entry to
    /// `(dest_apic_id, vector)` and flush the unit's interrupt cache.
    pub fn set_irte_affinity(
        handle: IrHandle,
        dest_apic_id: u32,
        vector: u8,
    ) -> Result<(), &'static str> {
        let rt = runtime().ok_or("iommu not initialized")?;
        match &rt.units {
            BackendUnits::IntelVtd { units, .. } => units
                .get(handle.unit_index as usize)
                .ok_or("vtd: invalid unit index")?
                .lock()
                .set_irte_affinity(handle.index, dest_apic_id, vector),
            BackendUnits::AmdVi { units, .. } => units
                .get(handle.unit_index as usize)
                .ok_or("amdvi: invalid unit index")?
                .lock()
                .set_irte_affinity(handle.device_id, handle.index, dest_apic_id, vector),
            BackendUnits::None => Err("iommu: no backend active"),
        }
    }

    /// Live-retarget an IOAPIC pin managed by Interrupt Remapping to `dest_apic_id`.
    pub fn set_ioapic_affinity(
        ioapic_id: u8,
        pin: u8,
        dest_apic_id: u32,
    ) -> Result<(), &'static str> {
        let rt = runtime().ok_or("iommu not initialized")?;
        match &rt.units {
            BackendUnits::IntelVtd { units, .. } => {
                for unit in units {
                    if unit
                        .lock()
                        .set_ioapic_affinity(ioapic_id, pin, dest_apic_id)?
                    {
                        return Ok(());
                    }
                }
                Err("vtd: IOAPIC pin not found in any unit")
            }
            BackendUnits::AmdVi { units, .. } => {
                for unit in units {
                    if unit
                        .lock()
                        .set_ioapic_affinity(ioapic_id, pin, dest_apic_id)?
                    {
                        return Ok(());
                    }
                }
                Err("amdvi: IOAPIC pin not found in any unit")
            }
            BackendUnits::None => Err("iommu: no backend active"),
        }
    }

    /// Release a previously allocated PCI MSI Interrupt Remapping entry.
    pub fn free_irte(handle: IrHandle) {
        let Some(rt) = runtime() else {
            return;
        };
        match &rt.units {
            BackendUnits::IntelVtd { units, .. } => {
                if let Some(unit) = units.get(handle.unit_index as usize) {
                    unit.lock().free_irte(handle.index);
                }
            }
            BackendUnits::AmdVi { units, .. } => {
                if let Some(unit) = units.get(handle.unit_index as usize) {
                    unit.lock().free_irte(handle.device_id, handle.index);
                }
            }
            BackendUnits::None => {}
        }
    }

    /// Unmap a previously mapped DMA region, invalidate the hardware IOTLB (and
    /// Device-TLBs for any PCIe ATS endpoints in the domain), reclaim any
    /// now-empty page-table frames, and return the IOVA interval.
    pub fn unmap_dma(mapping: DmaMapping) {
        let Some(rt) = runtime() else {
            return;
        };
        let Some(domain) = rt.domains.iter().find(|d| d.id == mapping.domain_id) else {
            return;
        };
        let freed_tables: Vec<PhysFrame> = {
            let mut inner = domain.inner.lock();
            let freed = match &mut inner.table {
                DomainTable::Vtd(slpt) => slpt.unmap_pages(mapping.iova, mapping.pages),
                DomainTable::AmdVi(pt) => pt.unmap_pages(mapping.iova, mapping.pages),
                DomainTable::Passthrough => Vec::new(),
            };

            // Invalidate hardware IOTLB (and Device-TLB for ATS endpoints)
            // BEFORE returning the IOVA interval or releasing empty table frames.
            let mut ats_flushed = 0u64;
            match &rt.units {
                BackendUnits::IntelVtd { units, .. } => {
                    let mut unit = units[domain.unit_index].lock();
                    let iotlb_res =
                        unit.invalidate_iotlb_pages(mapping.domain_id, mapping.iova, mapping.pages);
                    let dev_tlb_res = if !domain.ats_rids.is_empty() {
                        unit.invalidate_dev_tlb(&domain.ats_rids, mapping.iova, mapping.pages)
                    } else {
                        Ok(0)
                    };
                    drop(unit);
                    if let Err(error) = iotlb_res {
                        crate::kerror!("iommu: vtd invalidate failed: {}", error);
                    }
                    match dev_tlb_res {
                        Ok(n) => ats_flushed = n,
                        Err(error) => {
                            crate::kerror!("iommu: vtd dev-tlb invalidate failed: {}", error);
                        }
                    }
                }
                BackendUnits::AmdVi { units, .. } => {
                    let mut unit = units[domain.unit_index].lock();
                    let iotlb_res =
                        unit.invalidate_pages(mapping.domain_id, mapping.iova, mapping.pages);
                    let dev_tlb_res = if !domain.ats_rids.is_empty() {
                        unit.invalidate_dev_tlb(&domain.ats_rids, mapping.iova, mapping.pages)
                    } else {
                        Ok(0)
                    };
                    drop(unit);
                    if let Err(error) = iotlb_res {
                        crate::kerror!("iommu: amdvi invalidate failed: {}", error);
                    }
                    match dev_tlb_res {
                        Ok(n) => ats_flushed = n,
                        Err(error) => {
                            crate::kerror!("iommu: amdvi dev-tlb invalidate failed: {}", error);
                        }
                    }
                }
                BackendUnits::None => {}
            }
            if ats_flushed > 0 {
                rt.ats_invalidations
                    .fetch_add(ats_flushed, Ordering::Relaxed);
            }

            if let Some(allocator) = inner.iova.as_mut() {
                allocator.free(mapping.iova, mapping.pages);
            }
            freed
        };

        // Release pruned page-table frames outside all IOMMU locks.
        for frame in freed_tables {
            frame::release_contiguous(frame, AllocationOrder::ZERO);
        }
    }

    fn vfio_map_error_to_errno(err: VfioMapError) -> Errno {
        match err {
            VfioMapError::Unaligned | VfioMapError::Empty | VfioMapError::OutOfRange => {
                Errno::EINVAL
            }
            VfioMapError::ReservedOverlap | VfioMapError::Overlap => Errno::EEXIST,
            VfioMapError::NotFound => Errno::ENOENT,
            VfioMapError::Quarantined => Errno::EIO,
        }
    }

    fn alloc_vfio_domain_id(rt: &IommuRuntime, max_did: u16) -> Option<u16> {
        let max_static = rt.domains.iter().map(|d| d.id).max().unwrap_or(0);
        let min_id = max_static.checked_add(1)?;
        VFIO_DOMAIN_IDS.lock().alloc(min_id, max_did)
    }

    fn free_vfio_domain_id(domain_id: u16) {
        VFIO_DOMAIN_IDS.lock().free(domain_id);
    }

    fn destroy_domain_table(table: DomainTable) {
        let freed = match table {
            DomainTable::Vtd(slpt) => slpt.destroy(),
            DomainTable::AmdVi(pt) => pt.destroy(),
            DomainTable::Passthrough => Vec::new(),
        };
        for frame in freed {
            frame::release_contiguous(frame, AllocationOrder::ZERO);
        }
    }

    /// Return VFIO hardware capabilities summary (available even before binding).
    pub fn vfio_info() -> Option<VfioInfo> {
        let rt = runtime()?;
        if rt.mode != IommuMode::Strict || rt.backend_kind == BackendKind::None {
            return None;
        }
        let (aw_bits, allow_2m, allow_1g) = match &rt.units {
            BackendUnits::IntelVtd { aw_bits, .. } => {
                let has_domains = !rt.domains.is_empty();
                (
                    *aw_bits,
                    has_domains && rt.domains.iter().all(|d| d.allow_2m),
                    has_domains && rt.domains.iter().all(|d| d.allow_1g),
                )
            }
            BackendUnits::AmdVi { .. } => (48, true, true),
            BackendUnits::None => return None,
        };
        Some(VfioInfo {
            backend: rt.backend_kind,
            mode: rt.mode,
            aw_bits,
            allow_2m,
            allow_1g,
            ir_enabled: rt.ir_enabled,
            ats_enabled: rt.ats_devices > 0,
        })
    }

    /// Return all PCI member addresses belonging to `device`'s IOMMU group.
    ///
    /// Requires strict hardware IOMMU translation, active Interrupt Remapping,
    /// and a translated (non-passthrough) default domain.
    pub fn vfio_group_members(device: Address) -> Result<Vec<Address>, Errno> {
        let rt = runtime().ok_or(Errno::ENODEV)?;
        if rt.mode != IommuMode::Strict || rt.backend_kind == BackendKind::None || !rt.ir_enabled {
            return Err(Errno::ENODEV);
        }
        let domain = rt
            .domains
            .iter()
            .find(|d| d.members.contains(&device))
            .ok_or(Errno::ENODEV)?;
        if matches!(domain.inner.lock().table, DomainTable::Passthrough) {
            return Err(Errno::EINVAL);
        }
        Ok(domain.members.clone())
    }

    /// Allocate a fresh explicit-IOVA VFIO domain and atomically rebind the
    /// entire IOMMU group containing `device` onto it.
    pub fn create_vfio_domain(device: Address) -> Result<VfioDomainHandle, Errno> {
        let rt = runtime().ok_or(Errno::ENODEV)?;
        if rt.mode != IommuMode::Strict || rt.backend_kind == BackendKind::None || !rt.ir_enabled {
            return Err(Errno::ENODEV);
        }
        let default_domain = rt
            .domains
            .iter()
            .find(|d| d.members.contains(&device))
            .ok_or(Errno::ENODEV)?;

        let default_root = {
            let inner = default_domain.inner.lock();
            match &inner.table {
                DomainTable::Vtd(slpt) => slpt.root_phys(),
                DomainTable::AmdVi(pt) => pt.root_phys(),
                DomainTable::Passthrough => return Err(Errno::EINVAL),
            }
        };

        // Drain any stale pre-bind hardware faults before constructing the domain.
        poll_faults();

        // Check group uniqueness before allocating page tables or hardware state.
        if VFIO_DOMAINS
            .lock()
            .iter()
            .any(|d| d.group_id == default_domain.id)
        {
            return Err(Errno::EBUSY);
        }

        let (max_did, aw_bits, mut new_table, new_root_phys) = match &rt.units {
            BackendUnits::IntelVtd { units, .. } => {
                let (max_did, aw, coherent, snoop) = {
                    let u = units[default_domain.unit_index].lock();
                    (u.max_domain_id(), u.aw(), u.coherent(), u.snoop())
                };
                let slpt = Slpt::new(aw, coherent, snoop).ok_or(Errno::ENOMEM)?;
                let root = slpt.root_phys();
                (max_did, aw.bits(), DomainTable::Vtd(slpt), root)
            }
            BackendUnits::AmdVi { .. } => {
                let pt = AmdPageTable::new().ok_or(Errno::ENOMEM)?;
                let root = pt.root_phys();
                (u16::MAX, 48, DomainTable::AmdVi(pt), root)
            }
            BackendUnits::None => return Err(Errno::ENODEV),
        };

        // Identity-map firmware RMRR/IVMD unity ranges into the VFIO table while
        // keeping them reserved in `VfioRegionTable` so firmware DMA works and
        // userspace can never overlap or unmap them.
        for &(res_start, res_end) in &default_domain.reserved_ranges {
            let start = res_start & !0xfff;
            let end = res_end.checked_next_multiple_of(4096).unwrap_or(start);
            let pages = ((end.saturating_sub(start)) / 4096) as usize;
            if pages == 0 {
                continue;
            }
            let map_res = match &mut new_table {
                DomainTable::Vtd(slpt) => slpt.map_pages(
                    start,
                    start,
                    pages,
                    DmaAccess::READ_WRITE,
                    default_domain.allow_1g,
                    default_domain.allow_2m,
                ),
                DomainTable::AmdVi(pt) => pt.map_pages(
                    start,
                    start,
                    pages,
                    DmaAccess::READ_WRITE,
                    default_domain.allow_1g,
                    default_domain.allow_2m,
                ),
                DomainTable::Passthrough => Ok(()),
            };
            if map_res.is_err() {
                destroy_domain_table(new_table);
                return Err(Errno::ENOMEM);
            }
        }

        let Some(domain_id) = alloc_vfio_domain_id(rt, max_did) else {
            destroy_domain_table(new_table);
            return Err(Errno::ENOSPC);
        };

        let vfio_domain = Arc::new(VfioDomain {
            domain_id,
            group_id: default_domain.id,
            segment: default_domain.segment,
            unit_index: default_domain.unit_index,
            aw_bits,
            allow_1g: default_domain.allow_1g,
            allow_2m: default_domain.allow_2m,
            caching_mode: default_domain.caching_mode,
            members: default_domain.members.clone(),
            requester_ids: default_domain.requester_ids.clone(),
            ats_rids: default_domain.ats_rids.clone(),
            active: AtomicBool::new(false),
            quarantined: AtomicBool::new(false),
            inner: IrqSpinMutex::new(VfioDomainInner {
                regions: VfioRegionTable::new(aw_bits, default_domain.reserved_ranges.clone()),
                table: Some(new_table),
            }),
        });

        // Reserve group slot in VFIO_DOMAINS (inactive until hardware rebind succeeds).
        {
            let mut list = VFIO_DOMAINS.lock();
            if list.iter().any(|d| d.group_id == default_domain.id) {
                drop(list);
                if let Some(table) = vfio_domain.inner.lock().table.take() {
                    destroy_domain_table(table);
                }
                free_vfio_domain_id(domain_id);
                return Err(Errno::EBUSY);
            }
            list.push(Arc::clone(&vfio_domain));
        }

        // Rebind every Requester ID in the group from default_domain -> vfio_domain.
        let rebind_res = match &rt.units {
            BackendUnits::IntelVtd { units, .. } => units[default_domain.unit_index]
                .lock()
                .rebind_context_entries(
                    &default_domain.requester_ids,
                    &default_domain.ats_rids,
                    default_domain.id,
                    domain_id,
                    new_root_phys,
                ),
            BackendUnits::AmdVi { units, .. } => units[default_domain.unit_index]
                .lock()
                .rebind_device_domain(
                    &default_domain.requester_ids,
                    &default_domain.ats_rids,
                    default_domain.id,
                    domain_id,
                    new_root_phys,
                ),
            BackendUnits::None => Err("iommu: no backend"),
        };

        match rebind_res {
            Ok(ats_flushed) => {
                if ats_flushed > 0 {
                    rt.ats_invalidations
                        .fetch_add(ats_flushed, Ordering::Relaxed);
                }
                vfio_domain.active.store(true, Ordering::Release);
                Ok(VfioDomainHandle {
                    domain: vfio_domain,
                })
            }
            Err(error) => {
                crate::kerror!("iommu: vfio rebind failed: {}; rolling back", error);
                let rollback_ok = match &rt.units {
                    BackendUnits::IntelVtd { units, .. } => units[default_domain.unit_index]
                        .lock()
                        .rebind_context_entries(
                            &default_domain.requester_ids,
                            &default_domain.ats_rids,
                            domain_id,
                            default_domain.id,
                            default_root,
                        )
                        .is_ok(),
                    BackendUnits::AmdVi { units, .. } => units[default_domain.unit_index]
                        .lock()
                        .rebind_device_domain(
                            &default_domain.requester_ids,
                            &default_domain.ats_rids,
                            domain_id,
                            default_domain.id,
                            default_root,
                        )
                        .is_ok(),
                    BackendUnits::None => false,
                };
                VFIO_DOMAINS.lock().retain(|d| d.domain_id != domain_id);
                if rollback_ok {
                    if let Some(table) = vfio_domain.inner.lock().table.take() {
                        destroy_domain_table(table);
                    }
                    free_vfio_domain_id(domain_id);
                } else {
                    // Hardware may still point at `new_root_phys`/`domain_id`:
                    // intentionally skip `destroy_domain_table` (and DID recycle)
                    // so page-table frames stay allocated and prevent DMA UAF.
                    crate::kerror!(
                        "iommu: vfio rollback failed for did={}; leaking page tables to prevent UAF",
                        domain_id
                    );
                    let _ = vfio_domain.inner.lock().table.take();
                }
                Err(Errno::EIO)
            }
        }
    }

    /// Pre-validate an explicit-IOVA mapping (alignment, AW bounds, reserved
    /// apertures, overlaps, and quarantine) BEFORE pinning user RAM pages.
    pub fn vfio_validate_map(
        handle: &VfioDomainHandle,
        iova: u64,
        user_vaddr: u64,
        size: u64,
        access: DmaAccess,
    ) -> Result<(), Errno> {
        let region = VfioRegion {
            iova,
            size,
            access,
            user_vaddr,
        };
        handle
            .domain
            .inner
            .lock()
            .regions
            .validate_insert(region)
            .map_err(vfio_map_error_to_errno)
    }

    /// Map pinned user frames at exact `iova` into `handle`'s VFIO domain.
    pub fn vfio_map_frames(
        handle: &VfioDomainHandle,
        iova: u64,
        user_vaddr: u64,
        frames: &[PhysFrame],
        access: DmaAccess,
    ) -> Result<(), Errno> {
        let rt = runtime().ok_or(Errno::ENODEV)?;
        let pages = frames.len();
        let size = (pages as u64).checked_mul(4096).ok_or(Errno::EINVAL)?;
        let region = VfioRegion {
            iova,
            size,
            access,
            user_vaddr,
        };

        let mut inner = handle.domain.inner.lock();
        inner
            .regions
            .validate_insert(region)
            .map_err(vfio_map_error_to_errno)?;

        let contiguous = frames
            .windows(2)
            .all(|pair| pair[1].0 == pair[0].0.saturating_add(4096));
        let map_result = match inner.table.as_mut() {
            Some(DomainTable::Vtd(slpt)) => {
                if contiguous {
                    slpt.map_pages(
                        iova,
                        frames[0].0,
                        pages,
                        access,
                        handle.domain.allow_1g,
                        handle.domain.allow_2m,
                    )
                } else {
                    slpt.map_scatter(iova, frames, access)
                }
            }
            Some(DomainTable::AmdVi(pt)) => {
                if contiguous {
                    pt.map_pages(
                        iova,
                        frames[0].0,
                        pages,
                        access,
                        handle.domain.allow_1g,
                        handle.domain.allow_2m,
                    )
                } else {
                    pt.map_scatter(iova, frames, access)
                }
            }
            _ => return Err(Errno::ENODEV),
        };

        if let Err(error) = map_result {
            crate::kerror!("iommu: vfio_map_frames failed: {}", error);
            return Err(Errno::ENOMEM);
        }

        if handle.domain.caching_mode
            && let BackendUnits::IntelVtd { units, .. } = &rt.units
            && let Err(error) = units[handle.domain.unit_index]
                .lock()
                .invalidate_iotlb_pages(handle.domain.domain_id, iova, pages)
        {
            crate::kerror!("iommu: vfio caching-mode IOTLB flush failed: {}", error);
            handle.domain.quarantined.store(true, Ordering::Release);
            inner.regions.record_fault(VfioFaultRecord {
                address: iova,
                source_id: handle.domain.requester_ids.first().copied().unwrap_or(0),
                reason: 0xff,
                is_write: false,
            });
            return Err(Errno::EIO);
        }

        inner
            .regions
            .insert(region)
            .map_err(vfio_map_error_to_errno)?;
        Ok(())
    }

    /// Unmap exact `(iova, size)` from `handle`'s VFIO domain and flush hardware
    /// IOTLB + ATS Device-TLB BEFORE returning so callers can safely unpin frames.
    ///
    /// On hardware invalidation failure, quarantines the domain, leaks pruned
    /// page-table frames, and returns `Err(EIO)` so callers keep user RAM pinned.
    pub fn vfio_unmap_range(handle: &VfioDomainHandle, iova: u64, size: u64) -> Result<(), Errno> {
        let rt = runtime().ok_or(Errno::ENODEV)?;
        let freed_tables = {
            let mut inner = handle.domain.inner.lock();
            let removed = inner
                .regions
                .remove(iova, size)
                .map_err(vfio_map_error_to_errno)?;
            let pages = removed.pages();
            let freed = match inner.table.as_mut() {
                Some(DomainTable::Vtd(slpt)) => slpt.unmap_pages(iova, pages),
                Some(DomainTable::AmdVi(pt)) => pt.unmap_pages(iova, pages),
                _ => Vec::new(),
            };

            let mut ats_flushed = 0u64;
            let flush_res: Result<(), &'static str> = (|| match &rt.units {
                BackendUnits::IntelVtd { units, .. } => {
                    let mut unit = units[handle.domain.unit_index].lock();
                    unit.invalidate_iotlb_pages(handle.domain.domain_id, iova, pages)?;
                    if !handle.domain.ats_rids.is_empty() {
                        ats_flushed =
                            unit.invalidate_dev_tlb(&handle.domain.ats_rids, iova, pages)?;
                    }
                    Ok(())
                }
                BackendUnits::AmdVi { units, .. } => {
                    let mut unit = units[handle.domain.unit_index].lock();
                    unit.invalidate_pages(handle.domain.domain_id, iova, pages)?;
                    if !handle.domain.ats_rids.is_empty() {
                        ats_flushed =
                            unit.invalidate_dev_tlb(&handle.domain.ats_rids, iova, pages)?;
                    }
                    Ok(())
                }
                BackendUnits::None => Err("iommu: no backend"),
            })();

            if let Err(error) = flush_res {
                crate::kerror!(
                    "iommu: vfio_unmap_range flush failed ({}); quarantining and leaking {} table frame(s)",
                    error,
                    freed.len()
                );
                handle.domain.quarantined.store(true, Ordering::Release);
                inner.regions.record_fault(VfioFaultRecord {
                    address: iova,
                    source_id: handle.domain.requester_ids.first().copied().unwrap_or(0),
                    reason: 0xff,
                    is_write: false,
                });
                // Do NOT release `freed` or let caller unpin user RAM!
                return Err(Errno::EIO);
            }

            if ats_flushed > 0 {
                rt.ats_invalidations
                    .fetch_add(ats_flushed, Ordering::Relaxed);
            }
            freed
        };

        for frame in freed_tables {
            frame::release_contiguous(frame, AllocationOrder::ZERO);
        }
        Ok(())
    }

    /// Rebind the group back to its original kernel default domain, flush all
    /// hardware caches, destroy the VFIO page tables, and recycle its domain ID.
    ///
    /// Returns `true` if hardware rebind succeeded and callers may safely unpin
    /// user DMA frames; returns `false` if hardware rebind failed (page tables
    /// and DID are intentionally leaked to prevent DMA UAF).
    pub fn destroy_vfio_domain(handle: VfioDomainHandle) -> bool {
        let domain = handle.domain;
        let domain_id = domain.domain_id;

        let mut rebind_ok = false;
        if let Some(rt) = runtime()
            && let Some(default_domain) = rt.domains.iter().find(|d| d.id == domain.group_id)
        {
            let default_root = {
                let inner = default_domain.inner.lock();
                match &inner.table {
                    DomainTable::Vtd(slpt) => Some(slpt.root_phys()),
                    DomainTable::AmdVi(pt) => Some(pt.root_phys()),
                    DomainTable::Passthrough => None,
                }
            };
            if let Some(root_phys) = default_root {
                let res = match &rt.units {
                    BackendUnits::IntelVtd { units, .. } => {
                        units[domain.unit_index].lock().rebind_context_entries(
                            &domain.requester_ids,
                            &domain.ats_rids,
                            domain_id,
                            default_domain.id,
                            root_phys,
                        )
                    }
                    BackendUnits::AmdVi { units, .. } => {
                        units[domain.unit_index].lock().rebind_device_domain(
                            &domain.requester_ids,
                            &domain.ats_rids,
                            domain_id,
                            default_domain.id,
                            root_phys,
                        )
                    }
                    BackendUnits::None => Err("iommu: no backend"),
                };
                match res {
                    Ok(ats_flushed) => {
                        if ats_flushed > 0 {
                            rt.ats_invalidations
                                .fetch_add(ats_flushed, Ordering::Relaxed);
                        }
                        rebind_ok = true;
                    }
                    Err(error) => {
                        crate::kerror!(
                            "iommu: destroy_vfio_domain rebind failed for did={}: {}; leaking tables & DID",
                            domain_id,
                            error
                        );
                    }
                }
            }
        }

        // Remove from VFIO_DOMAINS AFTER hardware rebind completes so teardown
        // faults stay attributed and concurrent creates cannot race with rebind.
        domain.active.store(false, Ordering::Release);
        VFIO_DOMAINS.lock().retain(|d| d.domain_id != domain_id);

        let table = {
            let mut inner = domain.inner.lock();
            inner.regions.drain_all();
            inner.table.take()
        };
        if rebind_ok {
            if let Some(table) = table {
                destroy_domain_table(table);
            }
            free_vfio_domain_id(domain_id);
        } else {
            // Intentionally skip `destroy_domain_table` and DID recycle so
            // hardware-reachable page-table frames are never freed.
            let _ = table;
        }
        rebind_ok
    }

    pub fn vfio_fault_status(handle: &VfioDomainHandle) -> VfioFaultStatus {
        let inner = handle.domain.inner.lock();
        VfioFaultStatus {
            quarantined: inner.regions.is_quarantined(),
            fault_count: inner.regions.fault_count(),
            last_fault: inner.regions.last_fault(),
        }
    }

    pub fn vfio_clear_quarantine(handle: &VfioDomainHandle) {
        handle.domain.inner.lock().regions.clear_quarantine();
        handle.domain.quarantined.store(false, Ordering::Release);
    }

    pub fn backend() -> BackendKind {
        runtime().map_or(BackendKind::None, |rt| rt.backend_kind)
    }

    pub fn mode() -> IommuMode {
        runtime().map_or(IommuMode::Strict, |rt| rt.mode)
    }

    pub fn is_active() -> bool {
        runtime()
            .is_some_and(|rt| rt.backend_kind != BackendKind::None && rt.mode != IommuMode::Off)
    }

    pub fn queued_invalidation_enabled() -> bool {
        runtime().is_some_and(|rt| rt.qi_enabled)
    }

    pub fn intremap_enabled() -> bool {
        runtime().is_some_and(|rt| rt.ir_enabled)
    }

    pub fn x2apic_enabled() -> bool {
        runtime().is_some_and(|rt| rt.x2apic_enabled && interrupt_controller::x2apic_enabled())
    }

    pub fn irte_count() -> usize {
        let Some(rt) = runtime() else {
            return 0;
        };
        match &rt.units {
            BackendUnits::IntelVtd { units, .. } => {
                units.iter().map(|u| u.lock().irte_count()).sum()
            }
            BackendUnits::AmdVi { units, .. } => units.iter().map(|u| u.lock().irte_count()).sum(),
            BackendUnits::None => 0,
        }
    }

    pub fn hpet_count() -> usize {
        runtime().map_or(0, |rt| rt.hpet_count)
    }

    pub fn ats_device_count() -> usize {
        runtime().map_or(0, |rt| rt.ats_devices)
    }

    pub fn ats_invalidation_count() -> u64 {
        runtime().map_or(0, |rt| rt.ats_invalidations.load(Ordering::Relaxed))
    }

    pub fn mapped_2m_pages() -> usize {
        let Some(rt) = runtime() else {
            return 0;
        };
        let static_pages: usize = rt
            .domains
            .iter()
            .map(|d| d.inner.lock().table.mapped_2m_pages())
            .sum();
        let vfio_pages: usize = VFIO_DOMAINS
            .lock()
            .iter()
            .map(|d| {
                d.inner
                    .lock()
                    .table
                    .as_ref()
                    .map_or(0, DomainTable::mapped_2m_pages)
            })
            .sum();
        static_pages + vfio_pages
    }

    pub fn mapped_1g_pages() -> usize {
        let Some(rt) = runtime() else {
            return 0;
        };
        let static_pages: usize = rt
            .domains
            .iter()
            .map(|d| d.inner.lock().table.mapped_1g_pages())
            .sum();
        let vfio_pages: usize = VFIO_DOMAINS
            .lock()
            .iter()
            .map(|d| {
                d.inner
                    .lock()
                    .table
                    .as_ref()
                    .map_or(0, DomainTable::mapped_1g_pages)
            })
            .sum();
        static_pages + vfio_pages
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
        let rt = runtime()?;
        match &rt.units {
            BackendUnits::None => None,
            BackendUnits::IntelVtd { units, aw_bits, .. } => Some(alloc::format!(
                "Intel VT-d ({}, qi={}, ir={}, x2apic={}, ats={}, {} unit(s), {}-bit AW, {} domains)",
                rt.mode.as_str(),
                if rt.qi_enabled { "on" } else { "off" },
                if rt.ir_enabled { "on" } else { "off" },
                if x2apic_enabled() { "on" } else { "off" },
                rt.ats_devices,
                units.len(),
                aw_bits,
                rt.domains.len()
            )),
            BackendUnits::AmdVi { units, .. } => Some(alloc::format!(
                "AMD-Vi ({}, ir={}, x2apic={}, ats={}, {} unit(s), 48-bit AW, {} domains)",
                rt.mode.as_str(),
                if rt.ir_enabled { "on" } else { "off" },
                if x2apic_enabled() { "on" } else { "off" },
                rt.ats_devices,
                units.len(),
                rt.domains.len()
            )),
        }
    }

    /// `/proc/iommu`: backend, policy mode, QI/IR/x2APIC/ATS state, hardware units, domains, and faults.
    #[cfg(feature = "procfs")]
    pub fn proc_text() -> Vec<u8> {
        poll_faults();
        let mut text = String::new();
        let Some(rt) = runtime() else {
            let _ = writeln!(text, "backend: none");
            let _ = writeln!(text, "mode: strict");
            return text.into_bytes();
        };

        let irtes = irte_count();
        let huge_2m = mapped_2m_pages();
        let huge_1g = mapped_1g_pages();

        let _ = writeln!(text, "backend: {}", rt.backend_kind.as_str());
        let _ = writeln!(text, "mode: {}", rt.mode.as_str());
        let _ = writeln!(
            text,
            "queued_invalidation: {}",
            if rt.qi_enabled { "on" } else { "off" }
        );
        let _ = writeln!(
            text,
            "intremap: {}",
            if rt.ir_enabled { "on" } else { "off" }
        );
        let _ = writeln!(
            text,
            "x2apic: {}",
            if x2apic_enabled() { "on" } else { "off" }
        );
        let _ = writeln!(text, "irtes: {}", irtes);
        let _ = writeln!(text, "hpets: {}", rt.hpet_count);
        let _ = writeln!(text, "ats_devices: {}", rt.ats_devices);
        let _ = writeln!(text, "ats_invalidations: {}", ats_invalidation_count());
        let _ = writeln!(text, "mapped_2m_pages: {}", huge_2m);
        let _ = writeln!(text, "mapped_1g_pages: {}", huge_1g);
        let _ = writeln!(text, "faults: {}", fault_count());

        // Copy small unit snapshots out of each leaf `UnitLock` before
        // formatting into `String` so `UnitLock` never calls into `Heap`.
        match &rt.units {
            BackendUnits::None => {}
            BackendUnits::IntelVtd { units, .. } => {
                for unit_lock in units {
                    let snap = {
                        let u = unit_lock.lock();
                        (
                            u.index,
                            u.register_base,
                            u.segment,
                            u.aw.bits(),
                            u.caps.coherent(),
                            u.caps.caching_mode(),
                            u.caps.pass_through(),
                            u.caps.device_iotlb(),
                            u.qi_enabled(),
                            u.ir_enabled(),
                            u.x2apic_enabled(),
                            u.caps.supports_2m_pages(),
                            u.caps.supports_1g_pages(),
                            u.fault_vector,
                        )
                    };
                    let _ = writeln!(
                        text,
                        "unit {}: intel-vtd base={:#x} seg={} aw={}bit coherent={} cm={} pt={} di={} qi={} ir={} x2apic={} 2m={} 1g={} irq={:?}",
                        snap.0,
                        snap.1,
                        snap.2,
                        snap.3,
                        snap.4,
                        snap.5,
                        snap.6,
                        snap.7,
                        snap.8,
                        snap.9,
                        snap.10,
                        snap.11,
                        snap.12,
                        snap.13
                    );
                }
            }
            BackendUnits::AmdVi { units, .. } => {
                for unit_lock in units {
                    let snap = {
                        let u = unit_lock.lock();
                        (
                            u.index,
                            u.ivhd.iommu_base,
                            u.ivhd.segment,
                            u.ivhd.device_id,
                            u.efr,
                            u.iotlb_supported(),
                            u.ir_enabled,
                            u.x2apic_mode,
                            u.event_vector,
                        )
                    };
                    let _ = writeln!(
                        text,
                        "unit {}: amd-vi base={:#x} seg={} dev={} aw=48bit efr={:#x} iotlb={} ir={} x2apic={} irq={:?}",
                        snap.0,
                        snap.1,
                        snap.2,
                        Address::from_requester_id_in_segment(snap.2, snap.3),
                        snap.4,
                        snap.5,
                        snap.6,
                        snap.7,
                        snap.8
                    );
                }
            }
        }

        for domain in &rt.domains {
            let (pages, pages_2m, pages_1g) = {
                let inner = domain.inner.lock();
                (
                    inner.table.mapped_pages(),
                    inner.table.mapped_2m_pages(),
                    inner.table.mapped_1g_pages(),
                )
            };
            let _ = write!(
                text,
                "domain {}: seg={} unit={} pages={} pages_2m={} pages_1g={} ats={} reserved={} devs=",
                domain.id,
                domain.segment,
                domain.unit_index,
                pages,
                pages_2m,
                pages_1g,
                domain.ats_rids.len(),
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

        let vfio_domains: Vec<Arc<VfioDomain>> = VFIO_DOMAINS.lock().clone();
        let _ = writeln!(text, "vfio_domains: {}", vfio_domains.len());
        for d in vfio_domains {
            let (pages, quarantined, faults) = {
                let inner = d.inner.lock();
                (
                    inner.regions.total_mapped_pages(),
                    inner.regions.is_quarantined(),
                    inner.regions.fault_count(),
                )
            };
            let _ = writeln!(
                text,
                "vfio_domain {}: group={} pages={} quarantined={} faults={}",
                d.domain_id, d.group_id, pages, quarantined, faults
            );
        }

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
