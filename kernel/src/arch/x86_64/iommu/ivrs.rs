//! Pure ACPI `IVRS` (AMD-Vi I/O Virtualization Reporting Structure) table parser.
//!
//! Supports IVHD types `0x10`, `0x11`, and `0x40` (deduplicating per IOMMU
//! preferring `0x40` > `0x11` > `0x10`), all standard IVHD device entry formats,
//! and IVMD memory blocks (`0x20`, `0x21`, `0x22`).

use alloc::vec::Vec;

const IVRS_SIGNATURE: &[u8; 4] = b"IVRS";
const IVRS_HEADER_LEN: usize = 48;

/// IVHD block types.
pub const IVHD_TYPE_10: u8 = 0x10;
pub const IVHD_TYPE_11: u8 = 0x11;
pub const IVHD_TYPE_40: u8 = 0x40;

/// IVMD block types.
pub const IVMD_TYPE_ALL: u8 = 0x20;
pub const IVMD_TYPE_SPECIFIED: u8 = 0x21;
pub const IVMD_TYPE_RANGE: u8 = 0x22;

/// IVMD flags.
pub const IVMD_FLAG_UNITY: u8 = 1 << 0;
pub const IVMD_FLAG_READ: u8 = 1 << 1;
pub const IVMD_FLAG_WRITE: u8 = 1 << 2;
pub const IVMD_FLAG_EXCLUSION: u8 = 1 << 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IvrsError {
    TooShort,
    BadSignature,
    BadChecksum,
    BadLength,
    InvalidBlock,
    InvalidDeviceEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IvhdDeviceEntry {
    /// Covers all devices in the segment (`0x01`).
    All,
    /// Covers a single PCI Requester ID (`0x02`, `0x46`).
    Select { dev_id: u16 },
    /// Inclusive range `[start, end]` (`0x03` + `0x04`, `0x47` + `0x04`).
    Range { start: u16, end: u16 },
    /// Single device `dev_id` aliases to `alias_id` (`0x42`).
    AliasSelect { dev_id: u16, alias_id: u16 },
    /// Inclusive range `[start, end]` aliases to `alias_id` (`0x43` + `0x04`).
    AliasRange { start: u16, end: u16, alias_id: u16 },
    /// Special non-PCI device such as IOAPIC (`variety = 1`) or HPET (`variety = 2`) (`0x48`).
    Special {
        handle: u8,
        dev_id: u16,
        variety: u8,
    },
}

/// I/O Virtualization Hardware Definition (IVHD).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ivhd {
    pub block_type: u8,
    pub flags: u8,
    /// PCI Requester ID of the IOMMU itself.
    pub device_id: u16,
    pub capability_offset: u16,
    /// Physical MMIO base address (16 KiB).
    pub iommu_base: u64,
    pub segment: u16,
    pub iommu_info: u16,
    /// Extended Feature Register image from IVHD `0x11`/`0x40`, if present.
    pub efr_image: Option<u64>,
    pub entries: Vec<IvhdDeviceEntry>,
}

impl Ivhd {
    /// IVHD Flags bit 4 (`IotlbSup`): IOMMU supports Device-TLB (PCIe ATS).
    pub const FLAG_IOTLB_SUP: u8 = 1 << 4;

    pub const fn iotlb_supported(&self) -> bool {
        self.flags & Self::FLAG_IOTLB_SUP != 0
    }

    fn priority(&self) -> u8 {
        match self.block_type {
            IVHD_TYPE_40 => 3,
            IVHD_TYPE_11 => 2,
            IVHD_TYPE_10 => 1,
            _ => 0,
        }
    }

    /// Whether this IVHD covers the given 16-bit PCI Requester ID.
    pub fn covers(&self, dev_id: u16) -> bool {
        self.entries.iter().any(|entry| match *entry {
            IvhdDeviceEntry::All => true,
            IvhdDeviceEntry::Select { dev_id: id }
            | IvhdDeviceEntry::AliasSelect { dev_id: id, .. } => id == dev_id,
            IvhdDeviceEntry::Range { start, end }
            | IvhdDeviceEntry::AliasRange { start, end, .. } => (start..=end).contains(&dev_id),
            IvhdDeviceEntry::Special { .. } => false,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IvmdScope {
    All,
    Device(u16),
    Range { start: u16, end: u16 },
}

/// I/O Virtualization Memory Definition (IVMD).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ivmd {
    pub flags: u8,
    pub scope: IvmdScope,
    pub start_address: u64,
    pub memory_length: u64,
}

impl Ivmd {
    pub fn is_unity(&self) -> bool {
        self.flags & IVMD_FLAG_UNITY != 0
    }

    pub fn is_exclusion(&self) -> bool {
        self.flags & IVMD_FLAG_EXCLUSION != 0
    }

    pub fn readable(&self) -> bool {
        self.flags & IVMD_FLAG_READ != 0
    }

    pub fn writable(&self) -> bool {
        self.flags & IVMD_FLAG_WRITE != 0
    }

    pub fn applies_to(&self, dev_id: u16) -> bool {
        match self.scope {
            IvmdScope::All => true,
            IvmdScope::Device(id) => id == dev_id,
            IvmdScope::Range { start, end } => (start..=end).contains(&dev_id),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IvrsTable {
    pub iv_info: u32,
    pub efr_supported: bool,
    /// Virtual address size in bits (`VAsize + 1`).
    pub va_size: u8,
    /// Physical address size in bits (`PAsize + 1`).
    pub pa_size: u8,
    pub ivhds: Vec<Ivhd>,
    pub ivmds: Vec<Ivmd>,
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice: [u8; 8] = bytes.get(offset..offset + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(slice))
}

fn checksum_ok(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |acc, &byte| acc.wrapping_add(byte)) == 0
}

enum PendingRange {
    Range(u16),
    AliasRange { start: u16, alias: u16 },
}

fn parse_ivhd_entries(bytes: &[u8]) -> Result<Vec<IvhdDeviceEntry>, IvrsError> {
    let mut entries = Vec::new();
    let mut pending: Option<PendingRange> = None;
    let mut offset = 0;

    while offset < bytes.len() {
        let entry_type = bytes[offset];
        let size = match entry_type >> 6 {
            0b00 => 4,
            0b01 => 8,
            0b10 => 16,
            0b11 => {
                // Type 0xF0: ACPI HID entry (22-byte header + UIDLength at byte 21).
                if entry_type == 0xf0 {
                    if offset + 22 > bytes.len() {
                        return Err(IvrsError::InvalidDeviceEntry);
                    }
                    22 + bytes[offset + 21] as usize
                } else {
                    return Err(IvrsError::InvalidDeviceEntry);
                }
            }
            _ => unreachable!(),
        };
        if offset + size > bytes.len() {
            return Err(IvrsError::InvalidDeviceEntry);
        }

        let dev_id = read_u16(bytes, offset + 1).ok_or(IvrsError::InvalidDeviceEntry)?;
        match entry_type {
            // Pad entries (4-byte and 8-byte).
            0x00 | 0x40 => {}
            // All devices.
            0x01 => entries.push(IvhdDeviceEntry::All),
            // Select / Extended Select.
            0x02 | 0x46 => entries.push(IvhdDeviceEntry::Select { dev_id }),
            // Start of Range / Extended Start of Range.
            0x03 | 0x47 => {
                if pending.is_some() {
                    return Err(IvrsError::InvalidDeviceEntry);
                }
                pending = Some(PendingRange::Range(dev_id));
            }
            // End of Range.
            0x04 => match pending.take() {
                Some(PendingRange::Range(start)) if dev_id >= start => {
                    entries.push(IvhdDeviceEntry::Range { start, end: dev_id });
                }
                Some(PendingRange::AliasRange { start, alias }) if dev_id >= start => {
                    entries.push(IvhdDeviceEntry::AliasRange {
                        start,
                        end: dev_id,
                        alias_id: alias,
                    });
                }
                _ => return Err(IvrsError::InvalidDeviceEntry),
            },
            // Alias Select: byte 4 reserved, bytes 5..7 alias DeviceID, byte 7 reserved.
            0x42 => {
                let alias_id = read_u16(bytes, offset + 5).ok_or(IvrsError::InvalidDeviceEntry)?;
                entries.push(IvhdDeviceEntry::AliasSelect { dev_id, alias_id });
            }
            // Alias Start of Range.
            0x43 => {
                if pending.is_some() {
                    return Err(IvrsError::InvalidDeviceEntry);
                }
                let alias_id = read_u16(bytes, offset + 5).ok_or(IvrsError::InvalidDeviceEntry)?;
                pending = Some(PendingRange::AliasRange {
                    start: dev_id,
                    alias: alias_id,
                });
            }
            // Special Device (IOAPIC, HPET).
            0x48 => {
                let handle = bytes[offset + 4];
                let special_dev_id =
                    read_u16(bytes, offset + 5).ok_or(IvrsError::InvalidDeviceEntry)?;
                let variety = bytes[offset + 7];
                entries.push(IvhdDeviceEntry::Special {
                    handle,
                    dev_id: special_dev_id,
                    variety,
                });
            }
            // ACPI HID / unknown fixed-size entries: skip safely.
            _ => {}
        }

        offset += size;
    }

    if pending.is_some() {
        return Err(IvrsError::InvalidDeviceEntry);
    }

    Ok(entries)
}

/// Parse a raw ACPI `IVRS` table (including the 36-byte SDT header).
pub fn parse(bytes: &[u8]) -> Result<IvrsTable, IvrsError> {
    if bytes.len() < IVRS_HEADER_LEN {
        return Err(IvrsError::TooShort);
    }
    if &bytes[0..4] != IVRS_SIGNATURE {
        return Err(IvrsError::BadSignature);
    }
    let table_len = read_u32(bytes, 4).ok_or(IvrsError::TooShort)? as usize;
    if table_len < IVRS_HEADER_LEN || table_len > bytes.len() {
        return Err(IvrsError::BadLength);
    }
    let table = &bytes[..table_len];
    if !checksum_ok(table) {
        return Err(IvrsError::BadChecksum);
    }

    let iv_info = read_u32(table, 36).ok_or(IvrsError::TooShort)?;
    let efr_supported = iv_info & 1 != 0;
    let pa_size = (((iv_info >> 8) & 0x7f) as u8).saturating_add(1);
    let va_size = (((iv_info >> 15) & 0x7f) as u8).saturating_add(1);

    let mut ivhds: Vec<Ivhd> = Vec::new();
    let mut ivmds: Vec<Ivmd> = Vec::new();

    let mut offset = IVRS_HEADER_LEN;
    while offset < table.len() {
        if offset + 4 > table.len() {
            return Err(IvrsError::InvalidBlock);
        }
        let block_type = table[offset];
        let flags = table[offset + 1];
        let length = read_u16(table, offset + 2).ok_or(IvrsError::InvalidBlock)? as usize;
        if length < 4 || offset + length > table.len() {
            return Err(IvrsError::InvalidBlock);
        }
        let body = &table[offset..offset + length];

        match block_type {
            IVHD_TYPE_10 | IVHD_TYPE_11 | IVHD_TYPE_40 => {
                let header_len = if block_type == IVHD_TYPE_10 { 24 } else { 40 };
                if length < header_len {
                    return Err(IvrsError::InvalidBlock);
                }
                let device_id = read_u16(body, 4).ok_or(IvrsError::InvalidBlock)?;
                let capability_offset = read_u16(body, 6).ok_or(IvrsError::InvalidBlock)?;
                let iommu_base = read_u64(body, 8).ok_or(IvrsError::InvalidBlock)?;
                let segment = read_u16(body, 16).ok_or(IvrsError::InvalidBlock)?;
                let iommu_info = read_u16(body, 18).ok_or(IvrsError::InvalidBlock)?;
                let efr_image = if block_type == IVHD_TYPE_10 {
                    None
                } else {
                    Some(read_u64(body, 24).ok_or(IvrsError::InvalidBlock)?)
                };
                let entries = parse_ivhd_entries(&body[header_len..])?;
                let candidate = Ivhd {
                    block_type,
                    flags,
                    device_id,
                    capability_offset,
                    iommu_base,
                    segment,
                    iommu_info,
                    efr_image,
                    entries,
                };
                // Per AMD-Vi spec, firmware may emit multiple IVHD formats for
                // the same IOMMU; prefer 0x40 > 0x11 > 0x10.
                if let Some(existing) = ivhds.iter_mut().find(|existing| {
                    existing.segment == candidate.segment
                        && existing.device_id == candidate.device_id
                }) {
                    if candidate.priority() > existing.priority() {
                        *existing = candidate;
                    }
                } else {
                    ivhds.push(candidate);
                }
            }
            IVMD_TYPE_ALL | IVMD_TYPE_SPECIFIED | IVMD_TYPE_RANGE => {
                if length < 32 {
                    return Err(IvrsError::InvalidBlock);
                }
                let dev_id = read_u16(body, 4).ok_or(IvrsError::InvalidBlock)?;
                let aux = read_u16(body, 6).ok_or(IvrsError::InvalidBlock)?;
                let start_address = read_u64(body, 16).ok_or(IvrsError::InvalidBlock)?;
                let memory_length = read_u64(body, 24).ok_or(IvrsError::InvalidBlock)?;
                let scope = match block_type {
                    IVMD_TYPE_ALL => IvmdScope::All,
                    IVMD_TYPE_SPECIFIED => IvmdScope::Device(dev_id),
                    IVMD_TYPE_RANGE => {
                        if aux < dev_id {
                            return Err(IvrsError::InvalidBlock);
                        }
                        IvmdScope::Range {
                            start: dev_id,
                            end: aux,
                        }
                    }
                    _ => unreachable!(),
                };
                ivmds.push(Ivmd {
                    flags,
                    scope,
                    start_address,
                    memory_length,
                });
            }
            _ => {}
        }

        offset += length;
    }

    Ok(IvrsTable {
        iv_info,
        efr_supported,
        va_size,
        pa_size,
        ivhds,
        ivmds,
    })
}
