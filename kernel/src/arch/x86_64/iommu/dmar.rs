//! Pure ACPI `DMAR` (Intel VT-d DMA Remapping Reporting) table parser.
//!
//! Host-tested directly via `tools/host-tests`; contains no hardware I/O.

use alloc::vec::Vec;

const DMAR_SIGNATURE: &[u8; 4] = b"DMAR";
const DMAR_HEADER_LEN: usize = 48;

/// DMAR top-level flags (`DmarTable.flags`).
pub const DMAR_FLAG_INTR_REMAP: u8 = 1 << 0;

/// DMAR remapping hardware unit flags (`DRHD.flags`).
pub const DRHD_INCLUDE_PCI_ALL: u8 = 1 << 0;

/// Remapping structure types in the `DMAR` table.
const TYPE_DRHD: u16 = 0;
const TYPE_RMRR: u16 = 1;

/// Device scope types.
pub const SCOPE_PCI_ENDPOINT: u8 = 1;
pub const SCOPE_PCI_SUB_HIERARCHY: u8 = 2;
pub const SCOPE_IOAPIC: u8 = 3;
pub const SCOPE_MSI_CAPABLE_HPET: u8 = 4;
pub const SCOPE_ACPI_NAMESPACE: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmarError {
    TooShort,
    BadSignature,
    BadChecksum,
    BadLength,
    InvalidStructure,
    InvalidScope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceScope {
    pub scope_type: u8,
    pub enumeration_id: u8,
    pub start_bus: u8,
    /// `(device, function)` PCI path hops starting from `start_bus`.
    pub path: Vec<(u8, u8)>,
}

/// DMA Remapping Hardware Unit Definition (Type 0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drhd {
    pub flags: u8,
    pub segment: u16,
    pub register_base: u64,
    pub scopes: Vec<DeviceScope>,
}

impl Drhd {
    pub fn include_pci_all(&self) -> bool {
        self.flags & DRHD_INCLUDE_PCI_ALL != 0
    }
}

/// Reserved Memory Region Reporting structure (Type 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rmrr {
    pub segment: u16,
    pub base_address: u64,
    /// Inclusive end byte address from firmware.
    pub limit_address: u64,
    pub scopes: Vec<DeviceScope>,
}

impl Rmrr {
    /// Exclusive end address (page-aligned up if needed).
    pub fn end_exclusive(&self) -> u64 {
        self.limit_address.saturating_add(1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmarTable {
    /// Host Address Width in bits (`HAW + 1`, e.g. 39 or 48).
    pub host_address_width: u8,
    pub flags: u8,
    pub drhds: Vec<Drhd>,
    pub rmrrs: Vec<Rmrr>,
}

impl DmarTable {
    /// Whether the platform `DMAR` table advertises Interrupt Remapping support.
    pub const fn intr_remap_supported(&self) -> bool {
        self.flags & DMAR_FLAG_INTR_REMAP != 0
    }
}

/// Resolve a `DeviceScope`'s `(start_bus, path)` into a 16-bit PCI Requester
/// ID (`(bus << 8) | (dev << 3) | func`), using `bridge_secondary(bus, dev, func)`
/// to traverse intermediate PCI-to-PCI bridges when `path.len() > 1`.
pub fn resolve_scope_sid<F>(scope: &DeviceScope, mut bridge_secondary: F) -> Option<u16>
where
    F: FnMut(u8, u8, u8) -> Option<u8>,
{
    if scope.path.is_empty() {
        return None;
    }
    let mut bus = scope.start_bus;
    for (i, &(dev, func)) in scope.path.iter().enumerate() {
        if i + 1 == scope.path.len() {
            return Some(
                ((bus as u16) << 8) | (((dev & 0x1f) as u16) << 3) | ((func & 0x7) as u16),
            );
        }
        bus = bridge_secondary(bus, dev, func)?;
    }
    None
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

fn parse_scopes(bytes: &[u8]) -> Result<Vec<DeviceScope>, DmarError> {
    let mut scopes = Vec::new();
    let mut offset = 0;
    while offset < bytes.len() {
        if offset + 6 > bytes.len() {
            return Err(DmarError::InvalidScope);
        }
        let scope_type = bytes[offset];
        let length = bytes[offset + 1] as usize;
        if length < 6 || !length.is_multiple_of(2) || offset + length > bytes.len() {
            return Err(DmarError::InvalidScope);
        }
        let enumeration_id = bytes[offset + 4];
        let start_bus = bytes[offset + 5];
        let mut path = Vec::new();
        let mut hop = offset + 6;
        while hop + 2 <= offset + length {
            path.push((bytes[hop], bytes[hop + 1]));
            hop += 2;
        }
        scopes.push(DeviceScope {
            scope_type,
            enumeration_id,
            start_bus,
            path,
        });
        offset += length;
    }
    Ok(scopes)
}

/// Parse a raw ACPI `DMAR` table (including the 36-byte SDT header).
pub fn parse(bytes: &[u8]) -> Result<DmarTable, DmarError> {
    if bytes.len() < DMAR_HEADER_LEN {
        return Err(DmarError::TooShort);
    }
    if &bytes[0..4] != DMAR_SIGNATURE {
        return Err(DmarError::BadSignature);
    }
    let table_len = read_u32(bytes, 4).ok_or(DmarError::TooShort)? as usize;
    if table_len < DMAR_HEADER_LEN || table_len > bytes.len() {
        return Err(DmarError::BadLength);
    }
    let table = &bytes[..table_len];
    if !checksum_ok(table) {
        return Err(DmarError::BadChecksum);
    }

    let host_address_width = table[36].saturating_add(1);
    let flags = table[37];
    let mut drhds = Vec::new();
    let mut rmrrs = Vec::new();

    let mut offset = DMAR_HEADER_LEN;
    while offset < table.len() {
        if offset + 4 > table.len() {
            return Err(DmarError::InvalidStructure);
        }
        let kind = read_u16(table, offset).ok_or(DmarError::InvalidStructure)?;
        let length = read_u16(table, offset + 2).ok_or(DmarError::InvalidStructure)? as usize;
        if length < 4 || offset + length > table.len() {
            return Err(DmarError::InvalidStructure);
        }
        let body = &table[offset..offset + length];
        match kind {
            TYPE_DRHD => {
                if length < 16 {
                    return Err(DmarError::InvalidStructure);
                }
                let drhd_flags = body[4];
                let segment = read_u16(body, 6).ok_or(DmarError::InvalidStructure)?;
                let register_base = read_u64(body, 8).ok_or(DmarError::InvalidStructure)?;
                let scopes = parse_scopes(&body[16..])?;
                drhds.push(Drhd {
                    flags: drhd_flags,
                    segment,
                    register_base,
                    scopes,
                });
            }
            TYPE_RMRR => {
                if length < 24 {
                    return Err(DmarError::InvalidStructure);
                }
                let segment = read_u16(body, 6).ok_or(DmarError::InvalidStructure)?;
                let base_address = read_u64(body, 8).ok_or(DmarError::InvalidStructure)?;
                let limit_address = read_u64(body, 16).ok_or(DmarError::InvalidStructure)?;
                if limit_address < base_address {
                    return Err(DmarError::InvalidStructure);
                }
                let scopes = parse_scopes(&body[24..])?;
                rmrrs.push(Rmrr {
                    segment,
                    base_address,
                    limit_address,
                    scopes,
                });
            }
            // ATSR (2), RHSA (3), ANDD (4), SATC (5), SIDP (6), etc.
            _ => {}
        }
        offset += length;
    }

    Ok(DmarTable {
        host_address_width,
        flags,
        drhds,
        rmrrs,
    })
}
