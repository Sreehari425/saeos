//! MSI-X (Extended Message Signalled Interrupts, PCI capability `0x11`).
//!
//! Each table entry in BAR MMIO space has its own independent 64-bit message
//! address, 32-bit data word, and per-vector mask bit:
//!
//! ```text
//! Capability (+0x00, 12 bytes):
//!   +0x00  id (0x11), next, message control (bits 10:0 = N-1, 14 = FM, 15 = EN)
//!   +0x04  table offset (31:3) | table BIR (2:0)
//!   +0x08  PBA offset (31:3)   | PBA BIR (2:0)
//!
//! Table Entry i (16 bytes at table_base + i * 16):
//!   +0x00  message address low  (u32)
//!   +0x04  message address high (u32)
//!   +0x08  message data         (u32)
//!   +0x0c  vector control       (u32, bit 0 = masked)
//! ```

use super::config::{Address, COMMAND, COMMAND_INTX_DISABLE, ConfigSpace};

pub const CONTROL_ENABLE: u16 = 1 << 15;
pub const CONTROL_FUNCTION_MASK: u16 = 1 << 14;
const CONTROL_TABLE_SIZE_MASK: u16 = 0x07ff;
pub const ENTRY_MASKED: u32 = 1 << 0;
pub const ENTRY_SIZE: u64 = 16;

/// Parsed PCI MSI-X capability (`ID = 0x11`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsixCapability {
    pub offset: u8,
    /// Number of entries in the MSI-X table (`1..=2048`).
    pub table_size: u16,
    /// BAR index (`0..=5`) containing the MSI-X vector table.
    pub table_bar: u8,
    /// Byte offset inside `table_bar` (8-byte aligned).
    pub table_offset: u32,
    /// BAR index (`0..=5`) containing the Pending Bit Array.
    pub pba_bar: u8,
    /// Byte offset inside `pba_bar` (8-byte aligned).
    pub pba_offset: u32,
}

impl MsixCapability {
    pub fn read(config: &dyn ConfigSpace, address: Address, offset: u8) -> Self {
        let control = config.read16(address, offset + 2);
        let table = config.read32(address, offset + 4);
        let pba = config.read32(address, offset + 8);
        Self {
            offset,
            table_size: (control & CONTROL_TABLE_SIZE_MASK) + 1,
            table_bar: (table & 0x7) as u8,
            table_offset: table & !0x7,
            pba_bar: (pba & 0x7) as u8,
            pba_offset: pba & !0x7,
        }
    }

    pub const fn control_offset(&self) -> u8 {
        self.offset + 2
    }

    pub const fn table_bytes(&self) -> u64 {
        (self.table_size as u64) * ENTRY_SIZE
    }

    pub const fn entry_offset(index: u16) -> u64 {
        (index as u64) * ENTRY_SIZE
    }

    pub fn is_enabled(&self, config: &dyn ConfigSpace, address: Address) -> bool {
        config.read16(address, self.control_offset()) & CONTROL_ENABLE != 0
    }
}

/// Update MSI-X control bits (`ENABLE`, `FUNCTION_MASK`) and disable legacy
/// INTx when enabling MSI-X.
pub fn set_control(
    config: &dyn ConfigSpace,
    address: Address,
    capability: &MsixCapability,
    enable: bool,
    function_mask: bool,
) {
    let mut control = config.read16(address, capability.control_offset());
    control &= !(CONTROL_ENABLE | CONTROL_FUNCTION_MASK);
    if enable {
        control |= CONTROL_ENABLE;
    }
    if function_mask {
        control |= CONTROL_FUNCTION_MASK;
    }
    if enable {
        let command = config.read16(address, COMMAND);
        config.write16(address, COMMAND, command | COMMAND_INTX_DISABLE);
    }
    config.write16(address, capability.control_offset(), control);
}

#[cfg(not(host_model))]
pub fn write_entry(
    table_virt: u64,
    index: u16,
    addr_low: u32,
    addr_high: u32,
    data: u32,
    masked: bool,
) {
    use core::ptr::write_volatile;
    use core::sync::atomic::{Ordering, fence};

    let base = table_virt + MsixCapability::entry_offset(index);
    unsafe {
        // Mask entry while updating its message fields.
        write_volatile((base + 12) as *mut u32, ENTRY_MASKED);
        fence(Ordering::SeqCst);
        write_volatile(base as *mut u32, addr_low);
        write_volatile((base + 4) as *mut u32, addr_high);
        write_volatile((base + 8) as *mut u32, data);
        fence(Ordering::SeqCst);
        write_volatile(
            (base + 12) as *mut u32,
            if masked { ENTRY_MASKED } else { 0 },
        );
    }
}

#[cfg(not(host_model))]
pub fn read_entry(table_virt: u64, index: u16) -> (u32, u32, u32, u32) {
    use core::ptr::read_volatile;

    let base = table_virt + MsixCapability::entry_offset(index);
    unsafe {
        (
            read_volatile(base as *const u32),
            read_volatile((base + 4) as *const u32),
            read_volatile((base + 8) as *const u32),
            read_volatile((base + 12) as *const u32),
        )
    }
}
