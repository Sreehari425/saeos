//! Pure ACPI `MCFG` (PCI Express Memory-Mapped Configuration / ECAM) parser.
//!
//! Host-tested directly in `tools/host-tests`.

use alloc::vec::Vec;

const MCFG_SIGNATURE: &[u8; 4] = b"MCFG";
const MCFG_HEADER_LEN: usize = 44;
const MCFG_ENTRY_LEN: usize = 16;

/// Size of one PCI bus in ECAM MMIO space (32 devices × 8 functions × 4 KiB = 1 MiB).
pub const ECAM_BUS_BYTES: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McfgError {
    TooShort,
    BadSignature,
    BadChecksum,
    BadLength,
    InvalidEntry,
}

/// One PCI Express ECAM configuration allocation from ACPI `MCFG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McfgSegment {
    /// Physical base address corresponding to bus 0 of this allocation's
    /// segment (note: ACPI defines `base_address` as the base for bus 0, so
    /// bus `b` lives at `base_address + (b as u64) * ECAM_BUS_BYTES`).
    pub base_address: u64,
    pub segment: u16,
    pub start_bus: u8,
    pub end_bus: u8,
}

impl McfgSegment {
    pub const fn covers(&self, segment: u16, bus: u8) -> bool {
        self.segment == segment && bus >= self.start_bus && bus <= self.end_bus
    }

    /// Physical MMIO base of the 1 MiB ECAM window for `bus`.
    pub const fn bus_phys_base(&self, bus: u8) -> Option<u64> {
        if bus < self.start_bus || bus > self.end_bus {
            return None;
        }
        self.base_address.checked_add((bus as u64) * ECAM_BUS_BYTES)
    }

    /// Byte offset inside a bus's 1 MiB ECAM window for `(device, function, offset)`.
    pub const fn in_bus_offset(device: u8, function: u8, offset: u16) -> u64 {
        (((device & 0x1f) as u64) << 15)
            | (((function & 0x7) as u64) << 12)
            | ((offset & 0xffc) as u64)
    }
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
    bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b)) == 0
}

/// Parse a raw ACPI `MCFG` table into its ECAM segment descriptors.
pub fn parse(bytes: &[u8]) -> Result<Vec<McfgSegment>, McfgError> {
    if bytes.len() < MCFG_HEADER_LEN {
        return Err(McfgError::TooShort);
    }
    if &bytes[0..4] != MCFG_SIGNATURE {
        return Err(McfgError::BadSignature);
    }
    let table_len = read_u32(bytes, 4).ok_or(McfgError::TooShort)? as usize;
    if table_len < MCFG_HEADER_LEN || table_len > bytes.len() {
        return Err(McfgError::BadLength);
    }
    let table = &bytes[..table_len];
    if !checksum_ok(table) {
        return Err(McfgError::BadChecksum);
    }

    let payload = table_len - MCFG_HEADER_LEN;
    if !payload.is_multiple_of(MCFG_ENTRY_LEN) {
        return Err(McfgError::BadLength);
    }

    let mut segments = Vec::with_capacity(payload / MCFG_ENTRY_LEN);
    let mut offset = MCFG_HEADER_LEN;
    while offset + MCFG_ENTRY_LEN <= table_len {
        let base_address = read_u64(table, offset).ok_or(McfgError::InvalidEntry)?;
        let segment = read_u16(table, offset + 8).ok_or(McfgError::InvalidEntry)?;
        let start_bus = table[offset + 10];
        let end_bus = table[offset + 11];
        if base_address == 0 || start_bus > end_bus {
            return Err(McfgError::InvalidEntry);
        }
        segments.push(McfgSegment {
            base_address,
            segment,
            start_bus,
            end_bus,
        });
        offset += MCFG_ENTRY_LEN;
    }
    Ok(segments)
}
