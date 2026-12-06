//! PCIe Extended Capabilities & Address Translation Services (ATS, Ext Cap `0x000F`).
//!
//! PCIe functions expose a linked list of extended capabilities starting at
//! byte offset `0x100` in 4 KiB ECAM configuration space:
//!
//! ```text
//! Extended Capability Header (+0x00, 32-bit):
//!   [15:0]  Capability ID (`0x000F` = ATS)
//!   [19:16] Capability Version
//!   [31:20] Next Capability Offset (12-bit, dword-aligned; 0 = end)
//!
//! ATS Capability Register (+0x04, 16-bit):
//!   [4:0]   Invalidate Queue Depth (0 encodes 32)
//!   [5]     Page Aligned Request
//!
//! ATS Control Register (+0x06, 16-bit):
//!   [4:0]   Smallest Translation Unit (STU: `2^STU * 4 KiB`; 0 = 4 KiB)
//!   [15]    Enable
//! ```
//!
//! Pure configuration-space logic, host-tested in `tools/host-tests`.

use super::config::{Address, ConfigSpace};

/// First PCIe extended capability offset in ECAM space.
pub const EXT_CAP_OFFSET: u16 = 0x100;
/// PCIe Extended Capability ID for Address Translation Services (ATS).
pub const EXT_CAP_ID_ATS: u16 = 0x000F;

/// ATS Capability register bit 5: Page Aligned Request.
pub const ATS_CAP_PAGE_ALIGNED: u16 = 1 << 5;
/// ATS Control register bit 15: Enable ATS translation requests & Device-TLB.
pub const ATS_CTRL_ENABLE: u16 = 1 << 15;
/// Maximum hops when walking the PCIe extended capability list (guards cycles).
const MAX_EXT_CAP_HOPS: usize = 48;

/// Walk the PCIe extended capability list starting at `0x100`, returning the
/// byte offset of the first extended capability with ID `target_id`.
pub fn find_extended_capability(
    config: &dyn ConfigSpace,
    address: Address,
    target_id: u16,
) -> Option<u16> {
    let mut offset = EXT_CAP_OFFSET;
    let mut visited = [0u16; MAX_EXT_CAP_HOPS];
    let mut count = 0usize;

    while (EXT_CAP_OFFSET..=0x0ffc).contains(&offset) && count < MAX_EXT_CAP_HOPS {
        if visited[..count].contains(&offset) {
            return None;
        }
        visited[count] = offset;
        count += 1;

        let header = config.read32_ext(address, offset)?;
        if header == 0 || header == u32::MAX {
            return None;
        }
        let id = (header & 0xffff) as u16;
        if id == target_id {
            return Some(offset);
        }
        let next = ((header >> 20) & 0x0ffc) as u16;
        if next == 0 {
            return None;
        }
        offset = next;
    }
    None
}

/// Parsed PCIe ATS extended capability (`ID = 0x000F`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtsCapability {
    /// Byte offset in 4 KiB PCIe extended configuration space (`>= 0x100`).
    pub offset: u16,
    /// Raw 5-bit Invalidate Queue Depth field (`0` encodes 32).
    pub raw_queue_depth: u8,
    /// Effective maximum pending invalidations (`1..=32`).
    pub invalidate_queue_depth: u8,
    /// Endpoint requires Page-Aligned Translation Requests.
    pub page_aligned_request: bool,
}

impl AtsCapability {
    /// Discover and parse the ATS extended capability on `address`, if present.
    pub fn find(config: &dyn ConfigSpace, address: Address) -> Option<Self> {
        let offset = find_extended_capability(config, address, EXT_CAP_ID_ATS)?;
        Self::read(config, address, offset)
    }

    /// Read the ATS capability register at `offset`.
    pub fn read(config: &dyn ConfigSpace, address: Address, offset: u16) -> Option<Self> {
        let cap = config.read16_ext(address, offset + 4)?;
        let raw_queue_depth = (cap & 0x1f) as u8;
        let invalidate_queue_depth = if raw_queue_depth == 0 {
            32
        } else {
            raw_queue_depth
        };
        Some(Self {
            offset,
            raw_queue_depth,
            invalidate_queue_depth,
            page_aligned_request: cap & ATS_CAP_PAGE_ALIGNED != 0,
        })
    }

    pub const fn control_offset(&self) -> u16 {
        self.offset + 6
    }

    /// 5-bit `MIP` / `MaxPend` value to embed in VT-d / AMD-Vi Device-TLB
    /// invalidation descriptors (`0` means 32).
    pub const fn max_invs_pend(&self) -> u8 {
        self.raw_queue_depth & 0x1f
    }

    /// Whether ATS is currently enabled in the device's ATS Control register.
    pub fn is_enabled(&self, config: &dyn ConfigSpace, address: Address) -> bool {
        config
            .read16_ext(address, self.control_offset())
            .is_some_and(|ctrl| ctrl & ATS_CTRL_ENABLE != 0)
    }
}

/// Enable or disable ATS in the endpoint's ATS Control register (`STU = stu`,
/// where `0` selects 4 KiB Smallest Translation Unit). Returns `true` if the
/// write succeeded and read back with the requested enable state.
pub fn set_enabled(
    config: &dyn ConfigSpace,
    address: Address,
    cap: &AtsCapability,
    enable: bool,
    stu: u8,
) -> bool {
    let value = if enable {
        ATS_CTRL_ENABLE | u16::from(stu & 0x1f)
    } else {
        0
    };
    if !config.write16_ext(address, cap.control_offset(), value) {
        return false;
    }
    cap.is_enabled(config, address) == enable
}
