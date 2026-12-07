//! PCI configuration space: every function's 256-byte register file,
//! reached through a [`ConfigSpace`]. The kernel uses the legacy port
//! interface (`0xCF8`/`0xCFC`, "configuration mechanism #1"); the host model
//! uses a fake one, so everything above this trait is tested on the host.
//!
//! Hardware only does aligned 32-bit accesses here: the narrower helpers
//! read or modify the containing dword.

use core::fmt;

/// A function's location: PCI segment `0..=65535`, bus `0..=255`,
/// device `0..32`, function `0..8`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address {
    pub segment: u16,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}

impl Address {
    pub const fn new(bus: u8, device: u8, function: u8) -> Self {
        Self {
            segment: 0,
            bus,
            device,
            function,
        }
    }

    pub const fn new_in_segment(segment: u16, bus: u8, device: u8, function: u8) -> Self {
        Self {
            segment,
            bus,
            device,
            function,
        }
    }

    /// 16-bit PCI Requester ID (`bus:dev.fn` = `bus << 8 | dev << 3 | fn`).
    pub const fn requester_id(self) -> u16 {
        ((self.bus as u16) << 8)
            | (((self.device & 0x1f) as u16) << 3)
            | ((self.function & 0x7) as u16)
    }

    /// Reconstruct a segment-0 PCI address from a 16-bit Requester ID.
    pub const fn from_requester_id(id: u16) -> Self {
        Self::from_requester_id_in_segment(0, id)
    }

    /// Reconstruct a PCI address in `segment` from a 16-bit Requester ID.
    pub const fn from_requester_id_in_segment(segment: u16, id: u16) -> Self {
        Self {
            segment,
            bus: (id >> 8) as u8,
            device: ((id >> 3) & 0x1f) as u8,
            function: (id & 0x7) as u8,
        }
    }
}

impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.segment == 0 {
            write!(
                formatter,
                "{:02x}:{:02x}.{}",
                self.bus, self.device, self.function
            )
        } else {
            write!(
                formatter,
                "{:04x}:{:02x}:{:02x}.{}",
                self.segment, self.bus, self.device, self.function
            )
        }
    }
}

/// Access to configuration space. `offset` is a byte offset; implementors
/// only ever see 4-byte-aligned offsets.
pub trait ConfigSpace {
    fn read32(&self, address: Address, offset: u8) -> u32;
    fn write32(&self, address: Address, offset: u8, value: u32);

    fn read16(&self, address: Address, offset: u8) -> u16 {
        (self.read32(address, offset & !3) >> ((offset & 2) * 8)) as u16
    }

    fn read8(&self, address: Address, offset: u8) -> u8 {
        (self.read32(address, offset & !3) >> ((offset & 3) * 8)) as u8
    }

    fn write16(&self, address: Address, offset: u8, value: u16) {
        let aligned = offset & !3;
        let shift = (offset & 2) * 8;
        let old = self.read32(address, aligned);
        let new = (old & !(0xffff << shift)) | (u32::from(value) << shift);
        self.write32(address, aligned, new);
    }

    /// Read a 32-bit dword from 4 KiB PCIe extended configuration space
    /// (`offset` in `0..4096`, 4-byte aligned). Returns `None` when extended
    /// config space (ECAM) is unavailable for `address`.
    fn read32_ext(&self, _address: Address, _offset: u16) -> Option<u32> {
        None
    }

    /// Write a 32-bit dword in 4 KiB PCIe extended configuration space
    /// (`offset` in `0..4096`, 4-byte aligned). Returns `false` if unavailable.
    fn write32_ext(&self, _address: Address, _offset: u16, _value: u32) -> bool {
        false
    }

    fn read16_ext(&self, address: Address, offset: u16) -> Option<u16> {
        let aligned = offset & !3;
        let shift = (offset & 2) * 8;
        Some((self.read32_ext(address, aligned)? >> shift) as u16)
    }

    fn write16_ext(&self, address: Address, offset: u16, value: u16) -> bool {
        let aligned = offset & !3;
        let shift = (offset & 2) * 8;
        let Some(old) = self.read32_ext(address, aligned) else {
            return false;
        };
        let new = (old & !(0xffff << shift)) | (u32::from(value) << shift);
        self.write32_ext(address, aligned, new)
    }
}

// Standard header offsets.
pub const VENDOR_ID: u8 = 0x00;
pub const DEVICE_ID: u8 = 0x02;
pub const COMMAND: u8 = 0x04;
pub const STATUS: u8 = 0x06;
pub const REVISION: u8 = 0x08;
pub const PROG_IF: u8 = 0x09;
pub const SUBCLASS: u8 = 0x0a;
pub const CLASS: u8 = 0x0b;
pub const HEADER_TYPE: u8 = 0x0e;
pub const BAR0: u8 = 0x10;
/// Bridges (header type 1): the bus behind them.
pub const SECONDARY_BUS: u8 = 0x19;
/// Bridges (header type 1): highest bus number downstream of the bridge.
pub const SUBORDINATE_BUS: u8 = 0x1a;
pub const CAPABILITIES: u8 = 0x34;
pub const INTERRUPT_LINE: u8 = 0x3c;
pub const INTERRUPT_PIN: u8 = 0x3d;

// Command register bits.
pub const COMMAND_IO: u16 = 1 << 0;
pub const COMMAND_MEMORY: u16 = 1 << 1;
pub const COMMAND_BUS_MASTER: u16 = 1 << 2;
/// Stop the device raising its legacy INTx# line (it uses MSI instead).
pub const COMMAND_INTX_DISABLE: u16 = 1 << 10;
/// Status register: the capabilities list at 0x34 is valid.
pub const STATUS_CAPABILITIES: u16 = 1 << 4;

/// Capability IDs.
pub const CAPABILITY_MSI: u8 = 0x05;
pub const CAPABILITY_PCIE: u8 = 0x10;
pub const CAPABILITY_MSIX: u8 = 0x11;

/// PCIe Capability (`CAPABILITY_PCIE`) offsets and Function Level Reset bits.
pub const PCIE_DEV_CAP: u8 = 0x04;
pub const PCIE_DEV_CTL: u8 = 0x08;
pub const PCIE_DEV_STS: u8 = 0x0a;
pub const PCIE_DEV_CAP_FLR: u32 = 1 << 28;
pub const PCIE_DEV_CTL_INITIATE_FLR: u16 = 1 << 15;
pub const PCIE_DEV_STS_TRANS_PENDING: u16 = 1 << 5;

/// A vendor ID read from an empty slot.
pub const NO_DEVICE: u16 = 0xffff;

#[cfg(not(host_model))]
mod port {
    use super::{Address, ConfigSpace};
    use crate::arch::x86_64::cpu;
    use crate::sync::IrqSpinMutex;

    const CONFIG_ADDRESS: u16 = 0xcf8;
    const CONFIG_DATA: u16 = 0xcfc;

    /// Configuration mechanism #1. The address and data accesses form one
    /// operation, so a lock keeps two of them from interleaving.
    pub struct PortConfig {
        lock: IrqSpinMutex<()>,
    }

    impl PortConfig {
        pub const fn new() -> Self {
            Self {
                lock: IrqSpinMutex::new(()),
            }
        }
    }

    impl Default for PortConfig {
        fn default() -> Self {
            Self::new()
        }
    }

    fn select(address: Address, offset: u8) -> u32 {
        0x8000_0000
            | (u32::from(address.bus) << 16)
            | (u32::from(address.device & 0x1f) << 11)
            | (u32::from(address.function & 0x7) << 8)
            | u32::from(offset & 0xfc)
    }

    impl ConfigSpace for PortConfig {
        fn read32(&self, address: Address, offset: u8) -> u32 {
            if address.segment != 0 {
                return u32::MAX;
            }
            let _guard = self.lock.lock();
            unsafe {
                cpu::outl(CONFIG_ADDRESS, select(address, offset));
                cpu::inl(CONFIG_DATA)
            }
        }

        fn write32(&self, address: Address, offset: u8, value: u32) {
            if address.segment != 0 {
                return;
            }
            let _guard = self.lock.lock();
            unsafe {
                cpu::outl(CONFIG_ADDRESS, select(address, offset));
                cpu::outl(CONFIG_DATA, value);
            }
        }
    }

    /// Multi-segment ECAM (ACPI `MCFG`) configuration space with automatic
    /// fallback to legacy port `0xCF8`/`0xCFC` for segment 0.
    pub struct EcamConfig {
        port: PortConfig,
        state: IrqSpinMutex<EcamState>,
    }

    struct EcamState {
        segments: alloc::vec::Vec<super::super::mcfg::McfgSegment>,
        /// Lazily mapped 1 MiB bus windows: `(segment, bus, virt_base)`.
        mapped_buses: alloc::vec::Vec<(u16, u8, u64)>,
    }

    impl EcamConfig {
        pub const fn new() -> Self {
            Self {
                port: PortConfig::new(),
                state: IrqSpinMutex::new(EcamState {
                    segments: alloc::vec::Vec::new(),
                    mapped_buses: alloc::vec::Vec::new(),
                }),
            }
        }

        pub fn set_segments(&self, segments: alloc::vec::Vec<super::super::mcfg::McfgSegment>) {
            let mut state = self.state.lock();
            state.segments = segments;
            state.mapped_buses.clear();
        }

        pub fn segments(&self) -> alloc::vec::Vec<super::super::mcfg::McfgSegment> {
            self.state.lock().segments.clone()
        }

        fn bus_virt_base(&self, segment: u16, bus: u8) -> Option<u64> {
            let mut state = self.state.lock();
            if let Some(&(_, _, virt)) = state
                .mapped_buses
                .iter()
                .find(|&&(seg, b, _)| seg == segment && b == bus)
            {
                return Some(virt);
            }
            let phys = state
                .segments
                .iter()
                .find(|entry| entry.covers(segment, bus))
                .and_then(|entry| entry.bus_phys_base(bus))?;
            let virt = crate::mm::paging::map_mmio(
                crate::mm::PhysAddr(phys),
                super::super::mcfg::ECAM_BUS_BYTES,
            )
            .ok()?
            .0;
            state.mapped_buses.push((segment, bus, virt));
            Some(virt)
        }
    }

    impl Default for EcamConfig {
        fn default() -> Self {
            Self::new()
        }
    }

    impl ConfigSpace for EcamConfig {
        fn read32(&self, address: Address, offset: u8) -> u32 {
            if let Some(bus_virt) = self.bus_virt_base(address.segment, address.bus) {
                let off = super::super::mcfg::McfgSegment::in_bus_offset(
                    address.device,
                    address.function,
                    u16::from(offset),
                );
                return unsafe { core::ptr::read_volatile((bus_virt + off) as *const u32) };
            }
            self.port.read32(address, offset)
        }

        fn write32(&self, address: Address, offset: u8, value: u32) {
            if let Some(bus_virt) = self.bus_virt_base(address.segment, address.bus) {
                let off = super::super::mcfg::McfgSegment::in_bus_offset(
                    address.device,
                    address.function,
                    u16::from(offset),
                );
                unsafe { core::ptr::write_volatile((bus_virt + off) as *mut u32, value) };
                return;
            }
            self.port.write32(address, offset, value);
        }

        fn write16(&self, address: Address, offset: u8, value: u16) {
            if (offset & 1) == 0
                && let Some(bus_virt) = self.bus_virt_base(address.segment, address.bus)
            {
                // Native 16-bit MMIO write avoids clearing adjacent RW1C status
                // bits (e.g. STATUS at 0x06 or PCIE_DEV_STS at cap+0x0a).
                // `in_bus_offset` aligns down to 4 bytes, so add `offset & 2`.
                let off = super::super::mcfg::McfgSegment::in_bus_offset(
                    address.device,
                    address.function,
                    u16::from(offset),
                ) + u64::from(offset & 2);
                unsafe { core::ptr::write_volatile((bus_virt + off) as *mut u16, value) };
                return;
            }
            let aligned = offset & !3;
            let shift = (offset & 2) * 8;
            let old = self.read32(address, aligned);
            let new = (old & !(0xffff << shift)) | (u32::from(value) << shift);
            self.write32(address, aligned, new);
        }

        fn read32_ext(&self, address: Address, offset: u16) -> Option<u32> {
            if offset >= 4096 {
                return None;
            }
            if let Some(bus_virt) = self.bus_virt_base(address.segment, address.bus) {
                let off = super::super::mcfg::McfgSegment::in_bus_offset(
                    address.device,
                    address.function,
                    offset & !3,
                );
                return Some(unsafe { core::ptr::read_volatile((bus_virt + off) as *const u32) });
            }
            (offset < 256).then(|| self.port.read32(address, offset as u8))
        }

        fn write32_ext(&self, address: Address, offset: u16, value: u32) -> bool {
            if offset >= 4096 {
                return false;
            }
            if let Some(bus_virt) = self.bus_virt_base(address.segment, address.bus) {
                let off = super::super::mcfg::McfgSegment::in_bus_offset(
                    address.device,
                    address.function,
                    offset & !3,
                );
                unsafe { core::ptr::write_volatile((bus_virt + off) as *mut u32, value) };
                return true;
            }
            if offset < 256 {
                self.port.write32(address, offset as u8, value);
                return true;
            }
            false
        }
    }
}

#[cfg(not(host_model))]
pub use port::{EcamConfig, PortConfig};
