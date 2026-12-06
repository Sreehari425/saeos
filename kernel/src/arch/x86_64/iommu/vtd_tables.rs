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

    /// Page-walk Coherency (`ECAP.C`, bit 0). If false, `clflush` is required.
    pub const fn coherent(self) -> bool {
        self.ecap & (1 << 0) != 0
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

/// 64-bit Second-Level Page Table Entry (both directory and 4 KiB leaf).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct SlptEntry(pub u64);

impl SlptEntry {
    pub const EMPTY: Self = Self(0);
    pub const READ: u64 = 1 << 0;
    pub const WRITE: u64 = 1 << 1;
    pub const SNOOP: u64 = 1 << 11;
    const ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;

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

    pub const fn is_present(self) -> bool {
        self.0 & (Self::READ | Self::WRITE) != 0
    }

    pub const fn phys(self) -> u64 {
        self.0 & Self::ADDR_MASK
    }

    pub const fn readable(self) -> bool {
        self.0 & Self::READ != 0
    }

    pub const fn writable(self) -> bool {
        self.0 & Self::WRITE != 0
    }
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
            _ => "other VT-d fault",
        }
    }
}
