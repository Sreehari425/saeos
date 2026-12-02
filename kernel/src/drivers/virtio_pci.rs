//! Modern VirtIO PCI transport for polled split queues.

#[cfg(not(host_model))]
use crate::drivers::pci;
#[cfg(host_model)]
use crate::pci;
use pci::{
    config::ConfigSpace,
    device::{Bar, PciDevice},
};

pub(super) const CAP_VENDOR: u8 = 9;
pub(super) const CAP_COMMON: u8 = 1;
pub(super) const CAP_NOTIFY: u8 = 2;

#[derive(Clone, Copy)]
pub(super) struct Region {
    bar: usize,
    offset: u32,
    pub(super) length: u32,
}

#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub(super) common: Region,
    pub(super) notify: Region,
    pub(super) multiplier: u32,
}

pub(super) fn layout(config: &dyn ConfigSpace, device: &PciDevice) -> Result<Layout, &'static str> {
    let mut common = None;
    let mut notify = None;
    for &(id, offset) in &device.capabilities {
        if id != CAP_VENDOR {
            continue;
        }
        if !(0x40..=0xfc).contains(&offset) || offset & 3 != 0 {
            return Err("invalid VirtIO PCI capability offset");
        }
        let kind = config.read8(device.address, offset + 3);
        let minimum = match kind {
            CAP_COMMON => 16,
            CAP_NOTIFY => 20,
            _ => continue,
        };
        let cap_len = config.read8(device.address, offset + 2);
        if cap_len < minimum || u16::from(offset) + u16::from(cap_len) > 256 {
            return Err("truncated VirtIO PCI capability");
        }
        let region = Region {
            bar: usize::from(config.read8(device.address, offset + 4)),
            offset: config.read32(device.address, offset + 8),
            length: config.read32(device.address, offset + 12),
        };
        let required = if kind == CAP_COMMON { 56 } else { 2 };
        let alignment = if kind == CAP_COMMON { 4 } else { 2 };
        let Some(Some(Bar::Memory { address, size, .. })) = device.bars.get(region.bar) else {
            return Err("VirtIO PCI capability needs a memory BAR");
        };
        if region.length < required
            || address
                .checked_add(u64::from(region.offset))
                .is_none_or(|start| !start.is_multiple_of(alignment))
            || u64::from(region.offset) + u64::from(region.length) > *size
            || address.checked_add(*size).is_none()
        {
            return Err("invalid VirtIO PCI capability range");
        }
        if kind == CAP_COMMON {
            if common.replace(region).is_some() {
                return Err("duplicate VirtIO common capability");
            }
        } else if notify
            .replace((region, config.read32(device.address, offset + 16)))
            .is_some()
        {
            return Err("duplicate VirtIO notify capability");
        }
    }
    let common = common.ok_or("missing VirtIO common capability")?;
    let (notify, multiplier) = notify.ok_or("missing VirtIO notify capability")?;
    Ok(Layout {
        common,
        notify,
        multiplier,
    })
}

pub(super) fn notification_offset(
    region: Region,
    multiplier: u32,
    queue: u16,
) -> Result<u32, &'static str> {
    let offset = u32::from(queue)
        .checked_mul(multiplier)
        .ok_or("VirtIO notify offset overflow")?;
    if offset & 1 != 0 || offset.checked_add(2).is_none_or(|end| end > region.length) {
        return Err("VirtIO notify offset outside capability");
    }
    region
        .offset
        .checked_add(offset)
        .ok_or("VirtIO notify offset overflow")
}

#[cfg(not(host_model))]
mod registers {
    use super::{Layout, layout, notification_offset};
    use crate::drivers::pci::{
        self,
        config::{
            Address, COMMAND, COMMAND_BUS_MASTER, COMMAND_INTX_DISABLE, COMMAND_MEMORY, ConfigSpace,
        },
        device::{Bar, PciDevice},
    };
    use crate::mm::{PhysAddr, paging::map_mmio};
    use core::ptr::{read_volatile, write_volatile};

    const ACKNOWLEDGE: u8 = 1;
    const DRIVER: u8 = 2;
    const DRIVER_OK: u8 = 4;
    const FEATURES_OK: u8 = 8;
    const NEEDS_RESET: u8 = 64;
    const FAILED: u8 = 128;

    // Access aligned registers and fields inside the validated MMIO or DMA region.
    pub(crate) fn read<T: Copy>(base: u64, offset: u64) -> T {
        unsafe { read_volatile((base + offset) as *const T) }
    }

    pub(crate) fn write<T>(base: u64, offset: u64, value: T) {
        unsafe { write_volatile((base + offset) as *mut T, value) }
    }

    fn map_region(
        device: &PciDevice,
        bar: usize,
        offset: u32,
        len: u64,
    ) -> Result<u64, &'static str> {
        let Some(Bar::Memory { address, .. }) = device.bars[bar] else {
            return Err("VirtIO BAR is not MMIO");
        };
        let start = address + u64::from(offset);
        start
            .checked_add(len)
            .and_then(|end| end.checked_next_multiple_of(4096))
            .ok_or("VirtIO MMIO range overflow")?;
        map_mmio(PhysAddr(start), len).map(|address| address.0)
    }

    #[derive(Clone, Copy)]
    pub(crate) struct Transport {
        address: Address,
        common: u64,
        regions: Layout,
    }

    impl Transport {
        pub(crate) fn open(device: &PciDevice) -> Result<Self, &'static str> {
            let config = pci::config_space();
            let regions = layout(config, device)?;
            let common = map_region(device, regions.common.bar, regions.common.offset, 56)?;
            let address = device.address;
            let command = (config.read16(address, COMMAND) | COMMAND_MEMORY | COMMAND_INTX_DISABLE)
                & !COMMAND_BUS_MASTER;
            config.write16(address, COMMAND, command);
            let transport = Self {
                address,
                common,
                regions,
            };
            if !transport.reset() {
                return Err("VirtIO device reset timed out");
            }
            Ok(transport)
        }

        fn reset(self) -> bool {
            write(self.common, 0x14, 0u8);
            (0..100_000).any(|_| {
                core::hint::spin_loop();
                read::<u8>(self.common, 0x14) == 0
            })
        }

        pub(crate) fn negotiate_version_1(self) -> Result<(), &'static str> {
            let common = self.common;
            write(common, 0x14, ACKNOWLEDGE);
            write(common, 0x14, ACKNOWLEDGE | DRIVER);
            write(common, 0x00, 1u32);
            if read::<u32>(common, 0x04) & 1 == 0 {
                return Err("VirtIO device lacks VERSION_1");
            }
            write(common, 0x08, 0u32);
            write(common, 0x0c, 0u32);
            write(common, 0x08, 1u32);
            write(common, 0x0c, 1u32);
            write(common, 0x14, ACKNOWLEDGE | DRIVER | FEATURES_OK);
            if read::<u8>(common, 0x14) & FEATURES_OK == 0 {
                return Err("VirtIO device rejected features");
            }
            Ok(())
        }

        pub(crate) fn select_queue(
            self,
            device: &PciDevice,
            index: u16,
            size: u16,
        ) -> Result<u64, &'static str> {
            let common = self.common;
            if index >= read::<u16>(common, 0x12) {
                return Err("VirtIO request queue missing");
            }
            write(common, 0x16, index);
            if read::<u16>(common, 0x18) < size || read::<u16>(common, 0x1c) != 0 {
                return Err("invalid VirtIO queue geometry");
            }
            let region = self.regions.notify;
            let notify = notification_offset(region, self.regions.multiplier, read(common, 0x1e))?;
            let notify = map_region(device, region.bar, notify, 2)?;
            write(common, 0x18, size);
            if read::<u16>(common, 0x18) != size {
                return Err("VirtIO device rejected queue size");
            }
            Ok(notify)
        }

        pub(crate) fn enable_queue(self, desc: u64, avail: u64, used: u64) {
            for (register, address) in [(0x20, desc), (0x28, avail), (0x30, used)] {
                write(self.common, register, address as u32);
                write(self.common, register + 4, (address >> 32) as u32);
            }
            write(self.common, 0x1c, 1u16);
        }

        pub(crate) fn start(self) {
            let config = pci::config_space();
            let command = config.read16(self.address, COMMAND);
            config.write16(self.address, COMMAND, command | COMMAND_BUS_MASTER);
            write(
                self.common,
                0x14,
                ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK,
            );
        }

        pub(crate) fn ready(self) -> bool {
            read::<u8>(self.common, 0x14) & (NEEDS_RESET | FAILED | DRIVER_OK) == DRIVER_OK
        }

        pub(crate) fn mark_failed(self) {
            write(self.common, 0x14, read::<u8>(self.common, 0x14) | FAILED);
        }

        /// A caller can release its DMA buffers only after reset is confirmed.
        pub(crate) fn stop(self) -> bool {
            let stopped = self.reset();
            let config = pci::config_space();
            let command = config.read16(self.address, COMMAND);
            config.write16(self.address, COMMAND, command & !COMMAND_BUS_MASTER);
            stopped
        }
    }
}

#[cfg(not(host_model))]
pub(crate) use registers::{Transport, read, write};
