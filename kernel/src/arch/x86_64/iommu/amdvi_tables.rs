//! AMD-Vi (AMD I/O Virtualization Technology) register definitions,
//! Device Table Entries, I/O Page Table Entries, Command Buffer descriptors,
//! and Event Log decoders.
//!
//! Pure bitfield/descriptor logic, host-tested in `tools/host-tests`.

/// AMD-Vi MMIO register offsets (16 KiB MMIO aperture).
pub mod reg {
    pub const MMIO_SIZE: u64 = 0x4000;
    pub const DEV_TAB_BASE: u64 = 0x0000;
    pub const CMD_BUF_BASE: u64 = 0x0008;
    pub const EVT_LOG_BASE: u64 = 0x0010;
    pub const CONTROL: u64 = 0x0018;
    pub const EXCL_BASE: u64 = 0x0020;
    pub const EXCL_LIMIT: u64 = 0x0028;
    pub const EXT_FEATURES: u64 = 0x0030;
    pub const CMD_BUF_HEAD: u64 = 0x2000;
    pub const CMD_BUF_TAIL: u64 = 0x2008;
    pub const EVT_LOG_HEAD: u64 = 0x2010;
    pub const EVT_LOG_TAIL: u64 = 0x2018;
    pub const STATUS: u64 = 0x2020;
}

/// AMD-Vi `CONTROL` (`0x0018`) register bits.
pub mod ctrl {
    pub const IOMMU_EN: u64 = 1 << 0;
    pub const EVENT_LOG_EN: u64 = 1 << 2;
    pub const EVENT_INT_EN: u64 = 1 << 3;
    pub const COM_WAIT_INT_EN: u64 = 1 << 4;
    pub const COHERENT: u64 = 1 << 10;
    pub const CMD_BUF_EN: u64 = 1 << 12;
    /// Guest Virtual APIC / 128-bit IRTE Enable (`GAEn`, bit 17).
    pub const GA_EN: u64 = 1 << 17;
    /// x2APIC Mode Enable (`XTEn`, bit 50).
    pub const XT_EN: u64 = 1 << 50;
    /// Interrupt Capability x2APIC Enable (`IntCapXTEn`, bit 51).
    pub const INT_CAP_XT_EN: u64 = 1 << 51;
}

/// AMD-Vi `EXT_FEATURES` (`0x0030`) register bits.
pub mod efr {
    /// x2APIC Support (`XTSup`, bit 2).
    pub const XT_SUP: u64 = 1 << 2;
    /// Guest Virtual APIC / 128-bit IRTE Support (`GASup`, bit 7).
    pub const GA_SUP: u64 = 1 << 7;
}

/// AMD-Vi `STATUS` (`0x2020`) register bits.
pub mod status {
    pub const EVENT_OVERFLOW: u64 = 1 << 0;
    pub const EVENT_LOG_INT: u64 = 1 << 1;
    pub const COM_WAIT_INT: u64 = 1 << 2;
    pub const EVENT_LOG_RUN: u64 = 1 << 3;
    pub const CMD_BUF_RUN: u64 = 1 << 4;
}

/// Encode `DEV_TAB_BASE` (`0x0000`): 4 KiB-aligned `phys`, `size_bytes` a
/// multiple of 4 KiB up to 2 MiB (`SizeField = (size_bytes / 4096) - 1`).
pub const fn dev_tab_base_reg(phys: u64, size_bytes: usize) -> u64 {
    let size_field = ((size_bytes / 4096).saturating_sub(1) as u64) & 0x1ff;
    (phys & 0x000f_ffff_ffff_f000) | size_field
}

/// Encode `CMD_BUF_BASE` (`0x0008`) or `EVT_LOG_BASE` (`0x0010`):
/// `len_power` is `log2(entries)` in `8..=15` (e.g. `8` = 256 entries = 4 KiB).
pub const fn ring_base_reg(phys: u64, len_power: u8) -> u64 {
    (phys & 0x000f_ffff_ffff_f000) | (((len_power as u64) & 0xf) << 56)
}

/// 256-bit (32-byte) AMD-Vi Device Table Entry (DTE).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(C, align(32))]
pub struct DeviceTableEntry {
    pub words: [u64; 4],
}

impl DeviceTableEntry {
    pub const EMPTY: Self = Self { words: [0; 4] };

    const V: u64 = 1 << 0;
    pub const TV: u64 = 1 << 1;
    const MODE_SHIFT: u64 = 9;
    const ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;
    pub const IR: u64 = 1 << 61;
    pub const IW: u64 = 1 << 62;

    // `words[1]` (DTE bits 127:64)
    /// `I` (DTE bit 96 = `words[1]` bit 32): IOTLB / PCIe ATS Enable.
    const IOTLB_EN: u64 = 1 << 32;
    /// IoCtl = 0b01: forward legacy I/O space transactions untranslated.
    const IOCTL_FORWARD: u64 = 0b01 << 35;
    /// SysMgt = 0b01: forward system management messages untranslated.
    const SYSMGT_FORWARD: u64 = 0b01 << 40;

    // `words[2]` (DTE bits 191:128)
    /// `IV` (bit 128): Interrupt Remapping Table Valid.
    const IV: u64 = 1 << 0;
    const INT_TAB_LEN_SHIFT: u64 = 1;
    const IRT_ADDR_MASK: u64 = 0x000f_ffff_ffff_ffc0;
    const INTCTL_MASK: u64 = 0b11 << 60;
    /// IntCtl = 0b01 (bits 189:188): forward unmapped interrupts (MSI) without IRTE lookup.
    const INTCTL_FORWARD: u64 = 0b01 << 60;
    /// IntCtl = 0b10 (bits 189:188): remap interrupts through the Interrupt Remapping Table.
    const INTCTL_REMAP: u64 = 0b10 << 60;

    /// Build a DTE that translates DMA via a `levels`-level (3 or 4) AMD-Vi
    /// I/O Page Table rooted at `pt_root_phys`.
    pub const fn translated(pt_root_phys: u64, domain_id: u16, levels: u8) -> Self {
        let q0 = Self::V
            | Self::TV
            | (((levels as u64) & 0x7) << Self::MODE_SHIFT)
            | (pt_root_phys & Self::ADDR_MASK)
            | Self::IR
            | Self::IW;
        let q1 = (domain_id as u64) | Self::IOCTL_FORWARD | Self::SYSMGT_FORWARD;
        let q2 = Self::INTCTL_FORWARD;
        Self {
            words: [q0, q1, q2, 0],
        }
    }

    /// Build a DTE in passthrough mode (`V = 1, TV = 1, Mode = 0, IR = 1, IW = 1`).
    pub const fn passthrough(domain_id: u16) -> Self {
        let q0 = Self::V | Self::TV | Self::IR | Self::IW;
        let q1 = (domain_id as u64) | Self::IOCTL_FORWARD | Self::SYSMGT_FORWARD;
        let q2 = Self::INTCTL_FORWARD;
        Self {
            words: [q0, q1, q2, 0],
        }
    }

    /// Build a valid DTE that blocks all DMA (`V = 1, TV = 1, Mode = 0, IR = 0, IW = 0`)
    /// while still allowing standard interrupts through.
    pub const fn blocked(domain_id: u16) -> Self {
        let q0 = Self::V | Self::TV;
        let q1 = (domain_id as u64) | Self::IOCTL_FORWARD | Self::SYSMGT_FORWARD;
        let q2 = Self::INTCTL_FORWARD;
        Self {
            words: [q0, q1, q2, 0],
        }
    }

    pub const fn is_valid(self) -> bool {
        self.words[0] & Self::V != 0
    }

    pub const fn translation_valid(self) -> bool {
        self.words[0] & Self::TV != 0
    }

    pub const fn mode(self) -> u8 {
        ((self.words[0] >> Self::MODE_SHIFT) & 0x7) as u8
    }

    pub const fn pt_root_phys(self) -> u64 {
        self.words[0] & Self::ADDR_MASK
    }

    pub const fn domain_id(self) -> u16 {
        (self.words[1] & 0xffff) as u16
    }

    pub const fn ir(self) -> bool {
        self.words[0] & Self::IR != 0
    }

    pub const fn iw(self) -> bool {
        self.words[0] & Self::IW != 0
    }

    /// Enable Device-TLB / PCIe ATS translation requests (`I = 1`, DTE bit 96).
    pub const fn with_iotlb(mut self) -> Self {
        self.words[1] |= Self::IOTLB_EN;
        self
    }

    pub const fn iotlb_enabled(self) -> bool {
        self.words[1] & Self::IOTLB_EN != 0
    }

    /// Attach a legacy Interrupt Remapping Table (`IV = 1`, `IntCtl = 0b10`,
    /// `IG = 0`, `2^len_power` entries at 64-byte-aligned `irt_phys`).
    pub const fn with_interrupt_table(mut self, irt_phys: u64, len_power: u8) -> Self {
        let q2 = (self.words[2] & !(Self::INTCTL_MASK | Self::IRT_ADDR_MASK | 0x3f))
            | Self::IV
            | (((len_power as u64) & 0xf) << Self::INT_TAB_LEN_SHIFT)
            | (irt_phys & Self::IRT_ADDR_MASK)
            | Self::INTCTL_REMAP;
        self.words[2] = q2;
        self
    }

    pub const fn interrupt_valid(self) -> bool {
        self.words[2] & Self::IV != 0
    }

    pub const fn int_ctl(self) -> u8 {
        ((self.words[2] >> 60) & 0x3) as u8
    }

    pub const fn int_tab_len(self) -> u8 {
        ((self.words[2] >> Self::INT_TAB_LEN_SHIFT) & 0xf) as u8
    }

    pub const fn irt_root_phys(self) -> u64 {
        self.words[2] & Self::IRT_ADDR_MASK
    }
}

/// 32-bit AMD-Vi legacy Interrupt Remapping Table Entry (`GAEn = 0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct AmdIrte(pub u32);

impl AmdIrte {
    pub const EMPTY: Self = Self(0);
    const REMAP_EN: u32 = 1 << 0;
    const RQ_EOI: u32 = 1 << 5;

    /// Build a present physical-destination fixed-delivery IRTE (`IntType = 0`).
    pub const fn remapped(dest_apic_id: u8, vector: u8, request_eoi: bool) -> Self {
        let mut bits = Self::REMAP_EN | ((dest_apic_id as u32) << 8) | ((vector as u32) << 16);
        if request_eoi {
            bits |= Self::RQ_EOI;
        }
        Self(bits)
    }

    pub const fn is_enabled(self) -> bool {
        self.0 & Self::REMAP_EN != 0
    }

    pub const fn request_eoi(self) -> bool {
        self.0 & Self::RQ_EOI != 0
    }

    pub const fn destination(self) -> u8 {
        ((self.0 >> 8) & 0xff) as u8
    }

    pub const fn vector(self) -> u8 {
        ((self.0 >> 16) & 0xff) as u8
    }
}

/// 128-bit AMD-Vi x2APIC / VAPIC Interrupt Remapping Table Entry (`GAEn = 1`,
/// `GuestMode = 0`, AMD IOMMU Spec Table 22).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(C, align(16))]
pub struct AmdIrte128 {
    pub low: u64,
    pub high: u64,
}

impl AmdIrte128 {
    pub const EMPTY: Self = Self { low: 0, high: 0 };
    const REMAP_EN: u64 = 1 << 0;
    const RQ_EOI: u64 = 1 << 5;

    /// Build a present non-guest-mode 128-bit IRTE targeting 32-bit x2APIC ID
    /// `dest_apic_id` (`Destination[23:0]` in `low[31:8]`, `Vector` in
    /// `high[7:0]`, `Destination[31:24]` in `high[63:56]`).
    pub const fn remapped_x2apic(dest_apic_id: u32, vector: u8, request_eoi: bool) -> Self {
        let mut low = Self::REMAP_EN | (((dest_apic_id as u64) & 0x00ff_ffff) << 8);
        if request_eoi {
            low |= Self::RQ_EOI;
        }
        let high = (vector as u64) | ((((dest_apic_id >> 24) & 0xff) as u64) << 56);
        Self { low, high }
    }

    pub const fn is_enabled(self) -> bool {
        self.low & Self::REMAP_EN != 0
    }

    pub const fn request_eoi(self) -> bool {
        self.low & Self::RQ_EOI != 0
    }

    pub const fn vector(self) -> u8 {
        (self.high & 0xff) as u8
    }

    pub const fn destination(self) -> u32 {
        let lo = ((self.low >> 8) & 0x00ff_ffff) as u32;
        let hi = ((self.high >> 56) & 0xff) as u32;
        lo | (hi << 24)
    }
}

/// 64-bit AMD-Vi v1 I/O Page Table Entry (directory, 4 KiB leaf, or 2 MiB leaf).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct AmdPte(pub u64);

impl AmdPte {
    pub const EMPTY: Self = Self(0);
    pub const PR: u64 = 1 << 0;
    const NEXT_LEVEL_SHIFT: u64 = 9;
    const ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;
    const ADDR_2M_MASK: u64 = 0x000f_ffff_ffe0_0000;
    const ADDR_1G_MASK: u64 = 0x000f_ffff_c000_0000;
    pub const IR: u64 = 1 << 61;
    pub const IW: u64 = 1 << 62;

    /// Non-leaf page directory entry pointing to a child table at `next_level`
    /// (`3` for PML4->PDPT, `2` for PDPT->PD, `1` for PD->PT).
    pub const fn directory(child_phys: u64, next_level: u8) -> Self {
        Self(
            Self::PR
                | (((next_level as u64) & 0x7) << Self::NEXT_LEVEL_SHIFT)
                | (child_phys & Self::ADDR_MASK)
                | Self::IR
                | Self::IW,
        )
    }

    /// 4 KiB leaf entry (`NextLevel = 0`).
    pub const fn leaf(phys: u64, read: bool, write: bool) -> Self {
        let mut bits = Self::PR | (phys & Self::ADDR_MASK);
        if read {
            bits |= Self::IR;
        }
        if write {
            bits |= Self::IW;
        }
        Self(bits)
    }

    /// 2 MiB Level-1 (PD) leaf entry (`NextLevel = 0`, 2 MiB-aligned physical address).
    pub const fn leaf_2m(phys: u64, read: bool, write: bool) -> Self {
        let mut bits = Self::PR | (phys & Self::ADDR_2M_MASK);
        if read {
            bits |= Self::IR;
        }
        if write {
            bits |= Self::IW;
        }
        Self(bits)
    }

    /// 1 GiB Level-2 (PDPT) leaf entry (`NextLevel = 0`, 1 GiB-aligned physical address).
    pub const fn leaf_1g(phys: u64, read: bool, write: bool) -> Self {
        let mut bits = Self::PR | (phys & Self::ADDR_1G_MASK);
        if read {
            bits |= Self::IR;
        }
        if write {
            bits |= Self::IW;
        }
        Self(bits)
    }

    pub const fn is_present(self) -> bool {
        self.0 & Self::PR != 0
    }

    pub const fn next_level(self) -> u8 {
        ((self.0 >> Self::NEXT_LEVEL_SHIFT) & 0x7) as u8
    }

    /// True for 4 KiB (L0), 2 MiB (L1), and 1 GiB (L2) leaf entries (`PR = 1, NextLevel = 0`).
    pub const fn is_leaf(self) -> bool {
        self.is_present() && self.next_level() == 0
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
        self.0 & Self::IR != 0
    }

    pub const fn writable(self) -> bool {
        self.0 & Self::IW != 0
    }
}

/// 128-bit AMD-Vi Command Buffer descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(C, align(16))]
pub struct AmdCommand {
    pub words: [u32; 4],
}

impl AmdCommand {
    pub const OP_COMPLETION_WAIT: u32 = 0x01;
    pub const OP_INVALIDATE_DEVTAB_ENTRY: u32 = 0x02;
    pub const OP_INVALIDATE_IOMMU_PAGES: u32 = 0x03;
    pub const OP_INVALIDATE_IOTLB_PAGES: u32 = 0x04;
    pub const OP_INVALIDATE_INTERRUPT_TABLE: u32 = 0x05;
    pub const OP_INVALIDATE_IOMMU_ALL: u32 = 0x08;

    /// `COMPLETION_WAIT` with `S = 1` (store `value` to 8-byte-aligned
    /// `store_phys`) and `F = 1` (flush prior commands).
    pub const fn completion_wait(store_phys: u64, value: u64) -> Self {
        let low = ((store_phys as u32) & !0x7) | (1 << 0) | (1 << 2);
        let high = (((store_phys >> 32) as u32) & 0x000f_ffff) | (Self::OP_COMPLETION_WAIT << 28);
        Self {
            words: [low, high, value as u32, (value >> 32) as u32],
        }
    }

    /// `INVALIDATE_DEVTAB_ENTRY` for 16-bit PCI Requester ID `device_id`.
    pub const fn invalidate_devtab_entry(device_id: u16) -> Self {
        Self {
            words: [
                device_id as u32,
                Self::OP_INVALIDATE_DEVTAB_ENTRY << 28,
                0,
                0,
            ],
        }
    }

    /// `INVALIDATE_IOMMU_PAGES` for one 4 KiB page (`iova`) in `domain_id`.
    pub const fn invalidate_page(domain_id: u16, iova: u64) -> Self {
        let addr_lo = ((iova as u32) & !0xfff) | (1 << 1); // PDE = 1, S = 0
        let addr_hi = (iova >> 32) as u32;
        Self {
            words: [
                0,
                (domain_id as u32) | (Self::OP_INVALIDATE_IOMMU_PAGES << 28),
                addr_lo,
                addr_hi,
            ],
        }
    }

    /// `INVALIDATE_IOMMU_PAGES` covering the entire address space of `domain_id`
    /// (`Address = 0x7FFF_FFFF_FFFF_F000`, `S = 1`, `PDE = 1`).
    pub const fn invalidate_domain_pages(domain_id: u16) -> Self {
        let all_addr: u64 = 0x7fff_ffff_ffff_f000;
        let addr_lo = (all_addr as u32) | (1 << 0) | (1 << 1); // S = 1, PDE = 1
        let addr_hi = (all_addr >> 32) as u32;
        Self {
            words: [
                0,
                (domain_id as u32) | (Self::OP_INVALIDATE_IOMMU_PAGES << 28),
                addr_lo,
                addr_hi,
            ],
        }
    }

    /// `INVALIDATE_IOMMU_PAGES` for a power-of-two region `size_bytes >= 4096`
    /// starting at `iova` (naturally aligned to `size_bytes`). Uses AMD-Vi
    /// Table 58 `S = 1` address/mask encoding for regions `>= 8 KiB` (e.g. 2 MiB).
    pub const fn invalidate_pages_sized(domain_id: u16, iova: u64, size_bytes: u64) -> Self {
        if size_bytes <= 4096 {
            return Self::invalidate_page(domain_id, iova);
        }
        let encoded = (iova & !(size_bytes - 1)) | ((size_bytes >> 1) - 0x1000);
        let addr_lo = (encoded as u32) | (1 << 0) | (1 << 1); // S = 1, PDE = 1
        let addr_hi = (encoded >> 32) as u32;
        Self {
            words: [
                0,
                (domain_id as u32) | (Self::OP_INVALIDATE_IOMMU_PAGES << 28),
                addr_lo,
                addr_hi,
            ],
        }
    }

    /// `INVALIDATE_IOTLB_PAGES` (Device-TLB / PCIe ATS) for one 4 KiB page
    /// (`S = 0`, `GN = 0`) on endpoint `device_id`.
    pub const fn invalidate_iotlb_page(device_id: u16, max_pend: u8, iova: u64) -> Self {
        let dw0 = (device_id as u32) | (((max_pend as u32) & 0x1f) << 24);
        let dw1 = Self::OP_INVALIDATE_IOTLB_PAGES << 28;
        let dw2 = (iova as u32) & !0xfff;
        let dw3 = (iova >> 32) as u32;
        Self {
            words: [dw0, dw1, dw2, dw3],
        }
    }

    /// `INVALIDATE_IOTLB_PAGES` for a naturally-aligned power-of-two span
    /// `size_bytes >= 4096` using AMD-Vi Table 58 `S = 1` encoding.
    pub const fn invalidate_iotlb_sized(
        device_id: u16,
        max_pend: u8,
        iova: u64,
        size_bytes: u64,
    ) -> Self {
        if size_bytes <= 4096 {
            return Self::invalidate_iotlb_page(device_id, max_pend, iova);
        }
        let encoded = (iova & !(size_bytes - 1)) | ((size_bytes >> 1) - 0x1000);
        let dw0 = (device_id as u32) | (((max_pend as u32) & 0x1f) << 24);
        let dw1 = Self::OP_INVALIDATE_IOTLB_PAGES << 28;
        let dw2 = ((encoded as u32) & !0xfff) | (1 << 0); // S = 1
        let dw3 = (encoded >> 32) as u32;
        Self {
            words: [dw0, dw1, dw2, dw3],
        }
    }

    /// Full `INVALIDATE_IOTLB_PAGES` flush for endpoint `device_id`
    /// (`Address = 0x7FFF_FFFF_FFFF_F000`, `S = 1`).
    pub const fn invalidate_iotlb_all(device_id: u16, max_pend: u8) -> Self {
        let all_addr: u64 = 0x7fff_ffff_ffff_f000;
        let dw0 = (device_id as u32) | (((max_pend as u32) & 0x1f) << 24);
        let dw1 = Self::OP_INVALIDATE_IOTLB_PAGES << 28;
        let dw2 = (all_addr as u32) | (1 << 0); // S = 1
        let dw3 = (all_addr >> 32) as u32;
        Self {
            words: [dw0, dw1, dw2, dw3],
        }
    }

    /// `INVALIDATE_INTERRUPT_TABLE` for 16-bit `device_id`.
    pub const fn invalidate_interrupt_table(device_id: u16) -> Self {
        Self {
            words: [
                device_id as u32,
                Self::OP_INVALIDATE_INTERRUPT_TABLE << 28,
                0,
                0,
            ],
        }
    }

    /// `INVALIDATE_IOMMU_ALL`: flush all internal IOMMU caches.
    pub const fn invalidate_all() -> Self {
        Self {
            words: [0, Self::OP_INVALIDATE_IOMMU_ALL << 28, 0, 0],
        }
    }

    pub const fn opcode(self) -> u32 {
        self.words[1] >> 28
    }
}

/// Decoded 128-bit AMD-Vi Event Log entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmdEvent {
    IoPageFault {
        device_id: u16,
        domain_id: u16,
        address: u64,
        is_write: bool,
        present: bool,
        flags: u16,
    },
    Other {
        code: u8,
        device_id: u16,
        address: u64,
    },
}

impl AmdEvent {
    pub const CODE_ILLEGAL_DEV_TAB_ENTRY: u8 = 0x01;
    pub const CODE_IO_PAGE_FAULT: u8 = 0x02;
    pub const CODE_DEV_TAB_HW_ERROR: u8 = 0x03;
    pub const CODE_PAGE_TAB_HW_ERROR: u8 = 0x04;
    pub const CODE_ILLEGAL_COMMAND_ERROR: u8 = 0x05;
    pub const CODE_COMMAND_HW_ERROR: u8 = 0x06;

    /// True if AMD-Vi Event Log `code` carries a valid PCI DeviceID in
    /// `words[0][15:0]`. Command-buffer errors (`0x05`, `0x06`) carry the low
    /// command-buffer address instead and must never be attributed to a PCI
    /// device or VFIO domain.
    pub const fn is_device_scoped(code: u8) -> bool {
        !matches!(
            code,
            Self::CODE_ILLEGAL_COMMAND_ERROR | Self::CODE_COMMAND_HW_ERROR
        )
    }

    pub const fn decode(words: [u32; 4]) -> Self {
        let code = (words[1] >> 28) as u8;
        let device_id = (words[0] & 0xffff) as u16;
        let address = (words[2] as u64) | ((words[3] as u64) << 32);
        if code == Self::CODE_IO_PAGE_FAULT {
            let domain_id = (words[1] & 0xffff) as u16;
            let flags = ((words[1] >> 16) & 0x0fff) as u16;
            let present = flags & (1 << 4) != 0; // bit 20 in dw1
            let is_write = flags & (1 << 5) != 0; // bit 21 in dw1
            Self::IoPageFault {
                device_id,
                domain_id,
                address,
                is_write,
                present,
                flags,
            }
        } else {
            Self::Other {
                code,
                device_id,
                address,
            }
        }
    }

    pub const fn code_str(code: u8) -> &'static str {
        match code {
            0x01 => "illegal device table entry",
            0x02 => "I/O page fault",
            0x03 => "device table hardware error",
            0x04 => "page table hardware error",
            0x05 => "illegal command error",
            0x06 => "command hardware error",
            0x07 => "IOTLB invalidation timeout",
            0x08 => "invalid device request",
            _ => "other AMD-Vi event",
        }
    }
}
