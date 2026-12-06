//! Intel VT-d hardware register definitions and table entry encodings.
//!
//! Pure bitfield/descriptor logic, host-tested in `tools/host-tests`.

/// VT-d MMIO register offsets.
pub mod reg {
    pub const VER: u64 = 0x00;
    pub const CAP: u64 = 0x08;
    pub const ECAP: u64 = 0x10;
    pub const GCMD: u64 = 0x18;
    pub const GSTS: u64 = 0x1c;
    pub const RTADDR: u64 = 0x20;
    pub const CCMD: u64 = 0x28;
    pub const FSTS: u64 = 0x34;
    pub const FECTL: u64 = 0x38;
    pub const FEDATA: u64 = 0x3c;
    pub const FEADDR: u64 = 0x40;
    pub const FEUADDR: u64 = 0x44;
    pub const PMEN: u64 = 0x64;
    pub const IQH: u64 = 0x80;
    pub const IQT: u64 = 0x88;
    pub const IQA: u64 = 0x90;
    pub const IRTA: u64 = 0xb8;
}

/// Global Command / Global Status bits.
pub mod gcmd {
    pub const TE: u32 = 1 << 31;
    pub const SRTP: u32 = 1 << 30;
    pub const SFL: u32 = 1 << 29;
    pub const WBF: u32 = 1 << 27;
    pub const QIE: u32 = 1 << 26;
    pub const IRE: u32 = 1 << 25;
    pub const SIRTP: u32 = 1 << 24;
    pub const CFI: u32 = 1 << 23;
    /// Persistent status bits preserved across read-modify-write of `GSTS -> GCMD`
    /// (masks off one-shot bits `SRTP`, `SFL`, `WBF`, `SIRTP`).
    pub const PRESERVE_MASK: u32 = 0x96ff_ffff;
}

/// Fault Status / Fault Event Control bits.
pub mod fault {
    pub const FSTS_PFO: u32 = 1 << 0;
    pub const FSTS_PPF: u32 = 1 << 1;
    pub const FSTS_IQE: u32 = 1 << 4;
    pub const FSTS_ICE: u32 = 1 << 5;
    pub const FSTS_ITE: u32 = 1 << 6;
    pub const FSTS_FRI_SHIFT: u32 = 8;
    pub const FSTS_FRI_MASK: u32 = 0xff;
    pub const FECTL_IM: u32 = 1 << 31;
}

/// Protected Memory Enable register bits.
pub mod pmen {
    pub const EPM: u32 = 1 << 31;
    pub const PRS: u32 = 1 << 0;
}

/// Context-Cache Command (`CCMD`) bits.
pub mod ccmd {
    pub const ICC: u64 = 1 << 63;
    pub const CIRG_GLOBAL: u64 = 0b01 << 61;
    pub const CIRG_DOMAIN: u64 = 0b10 << 61;
    pub const CIRG_DEVICE: u64 = 0b11 << 61;

    pub const fn global_invalidate() -> u64 {
        ICC | CIRG_GLOBAL
    }

    pub const fn domain_invalidate(domain_id: u16) -> u64 {
        ICC | CIRG_DOMAIN | (domain_id as u64)
    }

    pub const fn device_invalidate(domain_id: u16, source_id: u16) -> u64 {
        ICC | CIRG_DEVICE | ((source_id as u64) << 16) | (domain_id as u64)
    }
}

/// IOTLB invalidation (`IOTLB_REG` / `IVA_REG`) helpers.
pub mod iotlb {
    pub const IVT: u64 = 1 << 63;
    pub const IIRG_GLOBAL: u64 = 0b01 << 60;
    pub const IIRG_DOMAIN: u64 = 0b10 << 60;
    pub const IIRG_PAGE: u64 = 0b11 << 60;
    pub const DR: u64 = 1 << 49;
    pub const DW: u64 = 1 << 48;

    pub const fn global_invalidate() -> u64 {
        IVT | IIRG_GLOBAL | DR | DW
    }

    pub const fn domain_invalidate(domain_id: u16) -> u64 {
        IVT | IIRG_DOMAIN | DR | DW | ((domain_id as u64) << 32)
    }

    pub const fn page_invalidate(domain_id: u16) -> u64 {
        IVT | IIRG_PAGE | DR | DW | ((domain_id as u64) << 32)
    }

    /// `IVA_REG` value: page-aligned IOVA, `IH = 0` (also flush paging caches),
    /// `AM = order` (`2^order` 4 KiB pages).
    pub const fn iva(iova: u64, order: u8) -> u64 {
        (iova & !0xfff) | ((order as u64) & 0x3f)
    }
}

/// Decoded VT-d Capability (`CAP`) and Extended Capability (`ECAP`) fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VtdCaps {
    pub cap: u64,
    pub ecap: u64,
}

impl VtdCaps {
    pub const fn new(cap: u64, ecap: u64) -> Self {
        Self { cap, ecap }
    }

    /// Maximum number of supported Domain IDs (`2^(4 + 2*ND)`).
    pub const fn max_domains(self) -> u32 {
        let nd = (self.cap & 0x7) as u32;
        1u32 << (4 + 2 * nd)
    }

    /// Required Write Buffer Flushing (`CAP.RWBF`, bit 4).
    pub const fn rwbf(self) -> bool {
        self.cap & (1 << 4) != 0
    }

    /// Caching Mode (`CAP.CM`, bit 7): when set, non-present -> present
    /// updates also require IOTLB invalidation.
    pub const fn caching_mode(self) -> bool {
        self.cap & (1 << 7) != 0
    }

    /// Supported Adjusted Guest Address Widths (`CAP.SAGAW`, bits 12:8).
    pub const fn sagaw(self) -> u8 {
        ((self.cap >> 8) & 0x1f) as u8
    }

    /// Supports 3-level (39-bit) second-level page tables.
    pub const fn supports_39bit(self) -> bool {
        self.sagaw() & (1 << 1) != 0
    }

    /// Supports 4-level (48-bit) second-level page tables.
    pub const fn supports_48bit(self) -> bool {
        self.sagaw() & (1 << 2) != 0
    }

    /// Fault Recording Register offset in bytes (`CAP.FRO * 16`).
    pub const fn fault_reg_offset(self) -> u64 {
        ((self.cap >> 24) & 0x3ff) * 16
    }

    /// Number of Fault Recording Registers (`CAP.NFR + 1`).
    pub const fn num_fault_regs(self) -> usize {
        (((self.cap >> 40) & 0xff) as usize) + 1
    }

    /// Maximum Guest Address Width (`CAP.MGAW + 1`).
    pub const fn mgaw(self) -> u8 {
        (((self.cap >> 16) & 0x3f) as u8).saturating_add(1)
    }

    /// Second-Level 2 MiB Large Page Support (`CAP.SLLPS` bit 0 = bit 34).
    pub const fn supports_2m_pages(self) -> bool {
        self.cap & (1 << 34) != 0
    }

    /// Second-Level 1 GiB Large Page Support (`CAP.SLLPS` bit 1 = bit 35).
    pub const fn supports_1g_pages(self) -> bool {
        self.cap & (1 << 35) != 0
    }

    /// Maximum Address Mask Value (`CAP.MAMV`, bits 53:48).
    pub const fn mamv(self) -> u8 {
        ((self.cap >> 48) & 0x3f) as u8
    }

    /// Page-walk Coherency (`ECAP.C`, bit 0). If false, `clflush` is required.
    pub const fn coherent(self) -> bool {
        self.ecap & (1 << 0) != 0
    }

    /// Queued Invalidation supported (`ECAP.QI`, bit 1).
    pub const fn qi(self) -> bool {
        self.ecap & (1 << 1) != 0
    }

    /// Device-TLB (PCIe ATS) supported (`ECAP.DI`, bit 2).
    pub const fn device_iotlb(self) -> bool {
        self.ecap & (1 << 2) != 0
    }

    /// Interrupt Remapping supported (`ECAP.IR`, bit 3).
    pub const fn ir(self) -> bool {
        self.ecap & (1 << 3) != 0
    }

    /// Extended Interrupt Mode (x2APIC) supported (`ECAP.EIM`, bit 4).
    pub const fn eim(self) -> bool {
        self.ecap & (1 << 4) != 0
    }

    /// Pass-Through translation type (`T = 0b10`) supported (`ECAP.PT`, bit 6).
    pub const fn pass_through(self) -> bool {
        self.ecap & (1 << 6) != 0
    }

    /// Snoop Control supported (`ECAP.SC`, bit 7).
    pub const fn snoop_control(self) -> bool {
        self.ecap & (1 << 7) != 0
    }

    /// IOTLB Register Offset in bytes (`ECAP.IRO * 16`).
    pub const fn iotlb_reg_offset(self) -> u64 {
        ((self.ecap >> 8) & 0x3ff) * 16
    }
}

/// Second-Level Page Table paging depth selected from `CAP.SAGAW`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressWidth {
    /// 3-level page table (39-bit IOVA, `AW = 0b001`).
    Bits39,
    /// 4-level page table (48-bit IOVA, `AW = 0b010`).
    Bits48,
}

impl AddressWidth {
    pub const fn bits(self) -> u8 {
        match self {
            Self::Bits39 => 39,
            Self::Bits48 => 48,
        }
    }

    pub const fn levels(self) -> usize {
        match self {
            Self::Bits39 => 3,
            Self::Bits48 => 4,
        }
    }

    pub const fn context_aw(self) -> u64 {
        match self {
            Self::Bits39 => 0b001,
            Self::Bits48 => 0b010,
        }
    }
}

/// 128-bit Legacy Root Table Entry (`256` entries per 4 KiB Root Table, indexed by PCI bus).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(C, align(16))]
pub struct RootEntry {
    pub low: u64,
    pub high: u64,
}

impl RootEntry {
    pub const EMPTY: Self = Self { low: 0, high: 0 };

    pub const fn present(context_table_phys: u64) -> Self {
        Self {
            low: (context_table_phys & 0x000f_ffff_ffff_f000) | 1,
            high: 0,
        }
    }

    pub const fn is_present(self) -> bool {
        self.low & 1 != 0
    }

    pub const fn context_table_phys(self) -> u64 {
        self.low & 0x000f_ffff_ffff_f000
    }
}

/// 128-bit Legacy Context Table Entry (`256` entries per 4 KiB Context Table, indexed by `dev << 3 | fn`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(C, align(16))]
pub struct ContextEntry {
    pub low: u64,
    pub high: u64,
}

impl ContextEntry {
    pub const EMPTY: Self = Self { low: 0, high: 0 };

    /// Translation Type `0b00`: untranslated requests translated via `slpt_phys`.
    pub const fn translated(slpt_phys: u64, domain_id: u16, aw: AddressWidth) -> Self {
        let low = (slpt_phys & 0x000f_ffff_ffff_f000) | 1;
        let high = ((domain_id as u64) << 8) | aw.context_aw();
        Self { low, high }
    }

    /// Translation Type `0b01`: untranslated requests translated via `slpt_phys`
    /// AND PCIe ATS Translation Requests / Translated Requests allowed
    /// (requires `ECAP.DI == 1` and Queued Invalidation).
    pub const fn translated_ats(slpt_phys: u64, domain_id: u16, aw: AddressWidth) -> Self {
        let low = (slpt_phys & 0x000f_ffff_ffff_f000) | (0b01 << 2) | 1;
        let high = ((domain_id as u64) << 8) | aw.context_aw();
        Self { low, high }
    }

    /// Translation Type `0b10`: Pass-Through (requires `ECAP.PT == 1`).
    pub const fn passthrough(domain_id: u16, aw: AddressWidth) -> Self {
        let low = (0b10 << 2) | 1;
        let high = ((domain_id as u64) << 8) | aw.context_aw();
        Self { low, high }
    }

    pub const fn is_present(self) -> bool {
        self.low & 1 != 0
    }

    pub const fn translation_type(self) -> u8 {
        ((self.low >> 2) & 0x3) as u8
    }

    pub const fn slpt_phys(self) -> u64 {
        self.low & 0x000f_ffff_ffff_f000
    }

    pub const fn domain_id(self) -> u16 {
        ((self.high >> 8) & 0xffff) as u16
    }

    pub const fn aw(self) -> u8 {
        (self.high & 0x7) as u8
    }
}

/// 64-bit Second-Level Page Table Entry (directory, 4 KiB leaf, or 2 MiB leaf).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct SlptEntry(pub u64);

impl SlptEntry {
    pub const EMPTY: Self = Self(0);
    pub const READ: u64 = 1 << 0;
    pub const WRITE: u64 = 1 << 1;
    /// Super-Page (`SP`, bit 7) — marks a Level-1 (PD) 2 MiB leaf entry.
    pub const SUPERPAGE: u64 = 1 << 7;
    pub const SNOOP: u64 = 1 << 11;
    const ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;
    const ADDR_2M_MASK: u64 = 0x000f_ffff_ffe0_0000;
    const ADDR_1G_MASK: u64 = 0x000f_ffff_c000_0000;

    pub const fn directory(child_phys: u64) -> Self {
        Self((child_phys & Self::ADDR_MASK) | Self::READ | Self::WRITE)
    }

    pub const fn leaf(phys: u64, read: bool, write: bool, snoop: bool) -> Self {
        let mut bits = phys & Self::ADDR_MASK;
        if read {
            bits |= Self::READ;
        }
        if write {
            bits |= Self::WRITE;
        }
        if snoop {
            bits |= Self::SNOOP;
        }
        Self(bits)
    }

    /// 2 MiB Level-1 (PD) super-page leaf entry (`SP = 1`).
    pub const fn leaf_2m(phys: u64, read: bool, write: bool, snoop: bool) -> Self {
        let mut bits = (phys & Self::ADDR_2M_MASK) | Self::SUPERPAGE;
        if read {
            bits |= Self::READ;
        }
        if write {
            bits |= Self::WRITE;
        }
        if snoop {
            bits |= Self::SNOOP;
        }
        Self(bits)
    }

    /// 1 GiB Level-2 (PDPT) super-page leaf entry (`SP = 1`).
    pub const fn leaf_1g(phys: u64, read: bool, write: bool, snoop: bool) -> Self {
        let mut bits = (phys & Self::ADDR_1G_MASK) | Self::SUPERPAGE;
        if read {
            bits |= Self::READ;
        }
        if write {
            bits |= Self::WRITE;
        }
        if snoop {
            bits |= Self::SNOOP;
        }
        Self(bits)
    }

    pub const fn is_present(self) -> bool {
        self.0 & (Self::READ | Self::WRITE) != 0
    }

    pub const fn is_superpage(self) -> bool {
        self.is_present() && (self.0 & Self::SUPERPAGE != 0)
    }

    pub const fn phys(self) -> u64 {
        self.0 & Self::ADDR_MASK
    }

    pub const fn phys_2m(self) -> u64 {
        self.0 & Self::ADDR_2M_MASK
    }

    pub const fn phys_1g(self) -> u64 {
        self.0 & Self::ADDR_1G_MASK
    }

    pub const fn readable(self) -> bool {
        self.0 & Self::READ != 0
    }

    pub const fn writable(self) -> bool {
        self.0 & Self::WRITE != 0
    }
}

/// Encode `IQA_REG` (`0x90`): 4 KiB-aligned `phys`, `DW = 0` (128-bit
/// descriptors), `QS = size_order` (`2^(size_order + 8)` descriptors; `0` = 256).
pub const fn iqa_reg(phys: u64, size_order: u8) -> u64 {
    (phys & 0x000f_ffff_ffff_f000) | ((size_order as u64) & 0x7)
}

/// Encode `IRTA_REG` (`0xB8`): 4 KiB-aligned `phys`, `S = size_order`
/// (`2^(S + 1)` entries; `7` = 256 entries = 4 KiB), `EIME` (false = xAPIC).
pub const fn irta_reg(phys: u64, size_order: u8, eime: bool) -> u64 {
    (phys & 0x000f_ffff_ffff_f000) | (if eime { 1 << 11 } else { 0 }) | ((size_order as u64) & 0xf)
}

/// 128-bit VT-d Queued Invalidation Descriptor (`DW = 0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(C, align(16))]
pub struct QiDescriptor {
    pub low: u64,
    pub high: u64,
}

impl QiDescriptor {
    pub const TYPE_CONTEXT: u64 = 0x01;
    pub const TYPE_IOTLB: u64 = 0x02;
    pub const TYPE_DEV_TLB: u64 = 0x03;
    pub const TYPE_IEC: u64 = 0x04;
    pub const TYPE_WAIT: u64 = 0x05;

    const GRAN_GLOBAL: u64 = 0b01 << 4;
    const GRAN_DOMAIN: u64 = 0b10 << 4;
    const GRAN_PAGE_OR_DEV: u64 = 0b11 << 4;
    const IOTLB_DW: u64 = 1 << 6;
    const IOTLB_DR: u64 = 1 << 7;
    const DEV_TLB_SIZE: u64 = 1 << 11;
    const WAIT_SW: u64 = 1 << 5;
    const WAIT_FN: u64 = 1 << 6;

    pub const fn context_global() -> Self {
        Self {
            low: Self::TYPE_CONTEXT | Self::GRAN_GLOBAL,
            high: 0,
        }
    }

    pub const fn context_domain(domain_id: u16) -> Self {
        Self {
            low: Self::TYPE_CONTEXT | Self::GRAN_DOMAIN | ((domain_id as u64) << 16),
            high: 0,
        }
    }

    pub const fn context_device(domain_id: u16, source_id: u16) -> Self {
        Self {
            low: Self::TYPE_CONTEXT
                | Self::GRAN_PAGE_OR_DEV
                | ((domain_id as u64) << 16)
                | ((source_id as u64) << 32),
            high: 0,
        }
    }

    pub const fn iotlb_global() -> Self {
        Self {
            low: Self::TYPE_IOTLB | Self::GRAN_GLOBAL | Self::IOTLB_DW | Self::IOTLB_DR,
            high: 0,
        }
    }

    pub const fn iotlb_domain(domain_id: u16) -> Self {
        Self {
            low: Self::TYPE_IOTLB
                | Self::GRAN_DOMAIN
                | Self::IOTLB_DW
                | Self::IOTLB_DR
                | ((domain_id as u64) << 16),
            high: 0,
        }
    }

    /// Page-selective IOTLB invalidation (`am` = `0` for 4 KiB, `9` for 2 MiB; `IH = 0`).
    pub const fn iotlb_page(domain_id: u16, iova: u64, am: u8) -> Self {
        Self {
            low: Self::TYPE_IOTLB
                | Self::GRAN_PAGE_OR_DEV
                | Self::IOTLB_DW
                | Self::IOTLB_DR
                | ((domain_id as u64) << 16),
            high: (iova & !0xfff) | ((am as u64) & 0x3f),
        }
    }

    /// Device-TLB (PCIe ATS) invalidation for one 4 KiB page (`S = 0`) on
    /// endpoint `source_id` (`mip` = 5-bit `MAX_INVS_PEND`, `0` means 32).
    pub const fn dev_tlb_page(source_id: u16, mip: u8, iova: u64) -> Self {
        Self {
            low: Self::TYPE_DEV_TLB | (((mip as u64) & 0x1f) << 16) | ((source_id as u64) << 32),
            high: iova & !0xfff,
        }
    }

    /// Device-TLB (PCIe ATS) invalidation for a naturally-aligned power-of-two
    /// span `size_bytes >= 4096` using VT-d `S = 1` lowest-zero-bit encoding.
    pub const fn dev_tlb_sized(source_id: u16, mip: u8, iova: u64, size_bytes: u64) -> Self {
        if size_bytes <= 4096 {
            return Self::dev_tlb_page(source_id, mip, iova);
        }
        let encoded = (iova & !(size_bytes - 1)) | ((size_bytes >> 1) - 0x1000);
        Self {
            low: Self::TYPE_DEV_TLB | (((mip as u64) & 0x1f) << 16) | ((source_id as u64) << 32),
            high: (encoded & !0xfff) | Self::DEV_TLB_SIZE,
        }
    }

    /// Full Device-TLB invalidation for endpoint `source_id`
    /// (`Address = 0x7FFF_FFFF_FFFF_F000`, `S = 1`).
    pub const fn dev_tlb_all(source_id: u16, mip: u8) -> Self {
        Self {
            low: Self::TYPE_DEV_TLB | (((mip as u64) & 0x1f) << 16) | ((source_id as u64) << 32),
            high: 0x7fff_ffff_ffff_f000 | Self::DEV_TLB_SIZE,
        }
    }

    /// Global Interrupt Entry Cache invalidation (`G = 0`).
    pub const fn iec_global() -> Self {
        Self {
            low: Self::TYPE_IEC,
            high: 0,
        }
    }

    /// Index-selective IEC invalidation (`G = 1`, `2^mask` entries at `index`).
    pub const fn iec_index(index: u16, mask: u8) -> Self {
        Self {
            low: Self::TYPE_IEC
                | (1 << 4)
                | (((mask as u64) & 0x1f) << 27)
                | ((index as u64) << 32),
            high: 0,
        }
    }

    /// Invalidation Wait Descriptor (`SW = 1, FN = 1`): writes `status_data`
    /// to 4-byte-aligned `status_phys` once all prior descriptors complete.
    pub const fn wait(status_phys: u64, status_data: u32) -> Self {
        Self {
            low: Self::TYPE_WAIT | Self::WAIT_SW | Self::WAIT_FN | ((status_data as u64) << 32),
            high: status_phys & !0x3,
        }
    }

    pub const fn descriptor_type(self) -> u8 {
        (self.low & 0xf) as u8
    }
}

/// 128-bit VT-d Interrupt Remapping Table Entry (`IM = 0`, remapped mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(C, align(16))]
pub struct VtdIrte {
    pub low: u64,
    pub high: u64,
}

impl VtdIrte {
    pub const EMPTY: Self = Self { low: 0, high: 0 };
    const PRESENT: u64 = 1 << 0;
    const TRIGGER_LEVEL: u64 = 1 << 4;
    /// `SVT = 0b01` (verify `SID` and `SQ`) with `SQ = 0b00` (exact 16-bit match).
    const SVT_VERIFY_SID: u64 = 0b01 << 18;

    /// Build a present xAPIC-mode (`EIME = 0`) remapped IRTE with exact
    /// Requester-ID validation (`SVT = 0b01, SQ = 0`).
    pub const fn remapped(
        dest_apic_id: u8,
        vector: u8,
        level_triggered: bool,
        source_id: u16,
    ) -> Self {
        let mut low = Self::PRESENT | ((vector as u64) << 16) | ((dest_apic_id as u64) << 40);
        if level_triggered {
            low |= Self::TRIGGER_LEVEL;
        }
        let high = (source_id as u64) | Self::SVT_VERIFY_SID;
        Self { low, high }
    }

    /// Build a present x2APIC-mode (`EIME = 1`) remapped IRTE carrying the full
    /// 32-bit x2APIC destination ID in `low[63:32]` with exact Requester-ID
    /// validation (`SVT = 0b01, SQ = 0`).
    pub const fn remapped_x2apic(
        dest_apic_id: u32,
        vector: u8,
        level_triggered: bool,
        source_id: u16,
    ) -> Self {
        let mut low = Self::PRESENT | ((vector as u64) << 16) | ((dest_apic_id as u64) << 32);
        if level_triggered {
            low |= Self::TRIGGER_LEVEL;
        }
        let high = (source_id as u64) | Self::SVT_VERIFY_SID;
        Self { low, high }
    }

    pub const fn is_present(self) -> bool {
        self.low & Self::PRESENT != 0
    }

    pub const fn vector(self) -> u8 {
        ((self.low >> 16) & 0xff) as u8
    }

    pub const fn dest_apic_id(self) -> u8 {
        ((self.low >> 40) & 0xff) as u8
    }

    pub const fn dest_apic_id_x2apic(self) -> u32 {
        (self.low >> 32) as u32
    }

    pub const fn level_triggered(self) -> bool {
        self.low & Self::TRIGGER_LEVEL != 0
    }

    pub const fn source_id(self) -> u16 {
        (self.high & 0xffff) as u16
    }

    pub const fn svt(self) -> u8 {
        ((self.high >> 18) & 0x3) as u8
    }
}

/// Encode the 32-bit VT-d remappable-format MSI address (`SHV = 0`, `data = 0`).
pub const fn remappable_msi_address(handle: u16) -> u32 {
    0xfee0_0000
        | (((handle as u32) & 0x7fff) << 5)
        | (1 << 4)
        | ((((handle as u32) >> 15) & 1) << 2)
}

/// Encode a 64-bit IOAPIC Redirection Table Entry `(low, high)` in Intel VT-d
/// remappable format (`bit 48 = 1`, `handle[14:0]` in `63:49`, `handle[15]` in `11`).
pub const fn remappable_ioapic_rte(
    handle: u16,
    vector: u8,
    active_low: bool,
    level_triggered: bool,
    masked: bool,
) -> (u32, u32) {
    let mut low = (vector as u32) | ((((handle as u32) >> 15) & 1) << 11);
    if active_low {
        low |= 1 << 13;
    }
    if level_triggered {
        low |= 1 << 15;
    }
    if masked {
        low |= 1 << 16;
    }
    let high = (((handle as u32) & 0x7fff) << 17) | (1 << 16);
    (low, high)
}

/// Decoded 128-bit Fault Recording Register (`FRCD`) entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VtdFaultRecord {
    pub fault_info: u64,
    pub source_id: u16,
    pub reason: u8,
    pub is_write: bool,
    pub address_type: u8,
}

impl VtdFaultRecord {
    /// Decode `(low, high)` from a 128-bit FRCD register. Returns `None` if `F == 0`.
    pub const fn decode(low: u64, high: u64) -> Option<Self> {
        if high & (1 << 63) == 0 {
            return None;
        }
        // In VT-d, `T` (bit 62 of high) = 1 means Read, 0 means Write.
        let is_read = high & (1 << 62) != 0;
        let address_type = ((high >> 60) & 0x3) as u8;
        let reason = ((high >> 32) & 0xff) as u8;
        let source_id = (high & 0xffff) as u16;
        let fault_info = low & !0xfff;
        Some(Self {
            fault_info,
            source_id,
            reason,
            is_write: !is_read,
            address_type,
        })
    }

    pub const fn reason_str(reason: u8) -> &'static str {
        match reason {
            0x01 => "root entry not present",
            0x02 => "context entry not present",
            0x03 => "invalid context entry",
            0x04 => "address exceeds AGAW",
            0x05 => "write permission fault",
            0x06 => "read permission fault",
            0x07 => "paging-entry address invalid",
            0x08 => "root table address invalid",
            0x09 => "context table address invalid",
            0x0a => "non-zero reserved in root entry",
            0x0b => "non-zero reserved in context entry",
            0x0c => "non-zero reserved in paging entry",
            0x0d => "DMA blocked by translation type",
            0x20 => "interrupt blocked (IRTA not latched)",
            0x21 => "IRTE index out of range",
            0x22 => "IRTE not present",
            0x23 => "invalid IRTA address",
            0x24 => "non-zero reserved in IRTE",
            0x25 => "compatibility-format interrupt blocked",
            0x26 => "interrupt source-ID verification failed",
            _ => "other VT-d fault",
        }
    }
}
