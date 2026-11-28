//! Polled modern VirtIO PCI entropy device. The device owns the DMA buffer
//! between publication in the available ring and a matching used entry.

#[cfg(not(host_model))]
use crate::drivers::pci;
#[cfg(host_model)]
use crate::pci;
use pci::{
    config::ConfigSpace,
    device::{Bar, PciDevice},
};

const CAP_VENDOR: u8 = 9;
const CAP_COMMON: u8 = 1;
const CAP_NOTIFY: u8 = 2;
const MAX_SEED: usize = 48;

#[derive(Clone, Copy)]
struct Region {
    bar: usize,
    offset: u32,
    length: u32,
}

struct Layout {
    common: Region,
    notify: Region,
    multiplier: u32,
}

fn layout(config: &dyn ConfigSpace, device: &PciDevice) -> Result<Layout, &'static str> {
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

fn notification_offset(region: Region, multiplier: u32, queue: u16) -> Result<u32, &'static str> {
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

fn completion(
    expected: u16,
    reported: u16,
    id: u32,
    len: u32,
    requested: usize,
) -> Result<usize, &'static str> {
    if reported != expected.wrapping_add(1)
        || id != 0
        || len == 0
        || len as usize > requested
        || requested > MAX_SEED
    {
        return Err("invalid VirtIO entropy used entry");
    }
    Ok(len as usize)
}

#[cfg(not(host_model))]
mod driver {
    use super::{MAX_SEED, completion, layout, notification_offset};
    use crate::drivers::pci::{
        self,
        config::{
            Address, COMMAND, COMMAND_BUS_MASTER, COMMAND_INTX_DISABLE, COMMAND_MEMORY, ConfigSpace,
        },
        device::{Bar, PciDevice},
    };
    use crate::mm::{
        PhysAddr,
        dma::{DmaBuffer, DmaConstraints},
        paging::map_mmio,
    };
    use crate::random::wipe;
    use crate::sync::IrqSpinMutex;
    use core::ptr::{read_volatile, write_volatile};

    const ACKNOWLEDGE: u8 = 1;
    const DRIVER: u8 = 2;
    const DRIVER_OK: u8 = 4;
    const FEATURES_OK: u8 = 8;
    const NEEDS_RESET: u8 = 64;
    const FAILED: u8 = 128;

    // One descriptor, one entry in each ring. Align used entries to 4 bytes.
    const DESC: u64 = 0;
    const AVAIL: u64 = 16;
    const USED: u64 = 24;
    const DATA: u64 = 64;

    struct Device {
        address: Address,
        common: u64,
        notify: u64,
        dma: DmaBuffer,
        used_index: u16,
        pending: Option<(usize, u64)>,
    }

    static DEVICE: IrqSpinMutex<Option<Device>> = IrqSpinMutex::new(None);

    // Register and ring offsets are aligned to the specified width, within
    // the validated MMIO or DMA allocation. The queue is owned by this driver.
    fn read<T: Copy>(base: u64, offset: u64) -> T {
        unsafe { read_volatile((base + offset) as *const T) }
    }

    fn write<T>(base: u64, offset: u64, value: T) {
        unsafe { write_volatile((base + offset) as *mut T, value) }
    }

    fn reset(common: u64) -> bool {
        write(common, 0x14, 0u8);
        (0..100_000).any(|_| {
            core::hint::spin_loop();
            read::<u8>(common, 0x14) == 0
        })
    }

    fn map_region(
        device: &PciDevice,
        bar: usize,
        offset: u32,
        len: u64,
    ) -> Result<u64, &'static str> {
        let Some(Bar::Memory { address, .. }) = device.bars[bar] else {
            return Err("VirtIO entropy BAR is not MMIO");
        };
        // The capability and register range have already been checked. Map
        // only the pages the driver touches, even when the BAR is large.
        let start = address + u64::from(offset);
        start
            .checked_add(len)
            .and_then(|end| end.checked_next_multiple_of(4096))
            .ok_or("VirtIO entropy MMIO range overflow")?;
        map_mmio(PhysAddr(start), len).map(|address| address.0)
    }

    pub fn matches(device: &PciDevice) -> bool {
        device.vendor == 0x1af4 && device.device_id == 0x1044
    }

    pub fn probe(device: &PciDevice) -> Result<(), &'static str> {
        let mut slot = DEVICE.lock();
        if slot.is_some() {
            return Err("only one VirtIO entropy device is supported");
        }
        let config = pci::config_space();
        let regions = layout(config, device)?;
        let address = device.address;
        let common = map_region(device, regions.common.bar, regions.common.offset, 56)?;

        let command = (config.read16(address, COMMAND) | COMMAND_MEMORY | COMMAND_INTX_DISABLE)
            & !COMMAND_BUS_MASTER;
        config.write16(address, COMMAND, command);
        if !reset(common) {
            return Err("VirtIO entropy reset timed out");
        }
        match initialize(device, common, &regions) {
            Ok(device) => {
                config.write16(address, COMMAND, command | COMMAND_BUS_MASTER);
                write(common, 0x14, ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK);
                *slot = Some(device);
                Ok(())
            }
            Err(error) => {
                write(common, 0x14, read::<u8>(common, 0x14) | FAILED);
                Err(error)
            }
        }
    }

    fn initialize(
        device: &PciDevice,
        common: u64,
        regions: &super::Layout,
    ) -> Result<Device, &'static str> {
        write(common, 0x14, ACKNOWLEDGE);
        write(common, 0x14, ACKNOWLEDGE | DRIVER);
        write(common, 0x00, 1u32);
        if read::<u32>(common, 0x04) & 1 == 0 {
            return Err("VirtIO entropy device lacks VERSION_1");
        }
        write(common, 0x08, 0u32);
        write(common, 0x0c, 0u32);
        write(common, 0x08, 1u32);
        write(common, 0x0c, 1u32);
        write(common, 0x14, ACKNOWLEDGE | DRIVER | FEATURES_OK);
        if read::<u8>(common, 0x14) & FEATURES_OK == 0 {
            return Err("VirtIO entropy rejected features");
        }
        if read::<u16>(common, 0x12) == 0 {
            return Err("VirtIO entropy request queue missing");
        }
        write(common, 0x16, 0u16);
        if read::<u16>(common, 0x18) == 0 || read::<u16>(common, 0x1c) != 0 {
            return Err("invalid VirtIO entropy queue geometry");
        }
        let notify_off = read::<u16>(common, 0x1e);
        let notify_offset = notification_offset(regions.notify, regions.multiplier, notify_off)?;
        let notify = map_region(device, regions.notify.bar, notify_offset, 2)?;
        write(common, 0x18, 1u16);
        if read::<u16>(common, 0x18) != 1 {
            return Err("VirtIO entropy rejected queue size");
        }
        let dma = DmaBuffer::new(DATA as usize + MAX_SEED, DmaConstraints::BELOW_4G)
            .map_err(|_| "could not allocate VirtIO entropy DMA buffer")?;
        let phys = dma.device_address().0;
        write(dma.as_ptr() as u64, AVAIL, 1u16); // VRING_AVAIL_F_NO_INTERRUPT
        for (register, offset) in [(0x20, DESC), (0x28, AVAIL), (0x30, USED)] {
            let value = phys + offset;
            write(common, register, value as u32);
            write(common, register + 4, (value >> 32) as u32);
        }
        dma.sync_for_device();
        write(common, 0x1c, 1u16);
        Ok(Device {
            address: device.address,
            common,
            notify,
            dma,
            used_index: 0,
            pending: None,
        })
    }

    impl Device {
        fn poll(&mut self, output: &mut [u8]) -> Result<usize, &'static str> {
            let status = read::<u8>(self.common, 0x14);
            if status & (NEEDS_RESET | FAILED) != 0 || status & DRIVER_OK == 0 {
                return Err("VirtIO entropy device is no longer ready");
            }
            let base = self.dma.as_ptr() as u64;
            let now = crate::time::now_ns();
            if let Some((requested, deadline)) = self.pending {
                let used = read::<u16>(base, USED + 2);
                if used == self.used_index {
                    if now >= deadline {
                        return Err("VirtIO entropy request timed out");
                    }
                    return Ok(0);
                }
                self.dma.sync_for_cpu();
                let count = completion(
                    self.used_index,
                    used,
                    read(base, USED + 4),
                    read(base, USED + 8),
                    requested,
                )?;
                if count > output.len() {
                    return Err("VirtIO entropy output buffer changed");
                }
                let data = &mut self.dma.as_mut_slice()[DATA as usize..DATA as usize + count];
                output[..count].copy_from_slice(data);
                wipe(data);
                self.used_index = used;
                self.pending = None;
                Ok(count)
            } else {
                let count = output.len().min(MAX_SEED);
                if count == 0 {
                    return Ok(0);
                }
                write(base, DESC, self.dma.device_address().0 + DATA);
                write(base, DESC + 8, count as u32);
                write(base, DESC + 12, 2u16); // VRING_DESC_F_WRITE
                write(base, AVAIL + 4, 0u16);
                self.dma.sync_for_device();
                write(base, AVAIL + 2, self.used_index.wrapping_add(1));
                self.dma.sync_for_device();
                write(self.notify, 0, 0u16);
                self.pending = Some((count, now.saturating_add(5_000_000_000)));
                Ok(0)
            }
        }

        fn stop(mut self) {
            let stopped = reset(self.common);
            let config = pci::config_space();
            let command = config.read16(self.address, COMMAND);
            config.write16(self.address, COMMAND, command & !COMMAND_BUS_MASTER);
            if stopped {
                self.dma.sync_for_cpu();
                wipe(&mut self.dma.as_mut_slice()[DATA as usize..]);
            } else {
                // Preserve DMA ownership if the device did not confirm reset.
                core::mem::forget(self.dma);
            }
        }
    }

    pub fn available() -> bool {
        DEVICE.lock().is_some()
    }

    pub fn poll(output: &mut [u8]) -> usize {
        let mut slot = DEVICE.lock();
        let Some(device) = slot.as_mut() else {
            return 0;
        };
        match device.poll(output) {
            Ok(count) => count,
            Err(error) => {
                slot.take().expect("active entropy device").stop();
                drop(slot);
                crate::kwarn!("{error}");
                0
            }
        }
    }
}

#[cfg(not(host_model))]
pub use driver::{available, matches, poll, probe};

#[cfg(all(test, host_model))]
mod tests {
    use super::*;
    use crate::pci::config::Address;
    use alloc::vec;

    struct Config([u8; 256]);

    impl ConfigSpace for Config {
        fn read32(&self, _: Address, offset: u8) -> u32 {
            let start = usize::from(offset);
            u32::from_le_bytes(self.0[start..start + 4].try_into().unwrap())
        }

        fn write32(&self, _: Address, _: u8, _: u32) {
            unreachable!()
        }
    }

    fn fixture() -> (Config, PciDevice) {
        let mut config = Config([0; 256]);
        config.0[0x42..0x45].copy_from_slice(&[16, CAP_COMMON, 0]);
        config.0[0x4c] = 56;
        config.0[0x52..0x55].copy_from_slice(&[20, CAP_NOTIFY, 0]);
        config.0[0x58] = 64;
        config.0[0x5c] = 32;
        config.0[0x60] = 4;
        let device = PciDevice {
            address: Address::new(0, 1, 0),
            vendor: 0x1af4,
            device_id: 0x1044,
            class: 0,
            subclass: 0,
            prog_if: 0,
            revision: 1,
            header_type: 0,
            multifunction: false,
            bars: [
                Some(Bar::Memory {
                    address: 0x1000,
                    size: 128,
                    prefetchable: false,
                    wide: false,
                }),
                None,
                None,
                None,
                None,
                None,
            ],
            interrupt_line: 0,
            interrupt_pin: 0,
            capabilities: vec![(CAP_VENDOR, 0x40), (CAP_VENDOR, 0x50)],
        };
        (config, device)
    }

    #[test]
    fn capability_bounds_and_notification() {
        let (mut config, mut device) = fixture();
        let map = layout(&config, &device).unwrap();
        assert_eq!(map.common.length, 56);
        assert_eq!(notification_offset(map.notify, map.multiplier, 7), Ok(92));
        assert!(notification_offset(map.notify, map.multiplier, 8).is_err());
        assert!(notification_offset(map.notify, u32::MAX, 2).is_err());
        config.0[0x42] = 14;
        assert!(layout(&config, &device).is_err());
        config.0[0x42] = 16;
        config.0[0x58] = 100;
        assert!(layout(&config, &device).is_err());
        config.0[0x58] = 64;
        device.capabilities.push((CAP_VENDOR, 0x40));
        assert!(layout(&config, &device).is_err());
        device.capabilities.pop();
        device.capabilities.push((CAP_VENDOR, 0xff));
        assert!(layout(&config, &device).is_err());
    }

    #[test]
    fn completion_wrap_and_short_buffers() {
        assert_eq!(completion(u16::MAX, 0, 0, 2, 48), Ok(2));
        assert_eq!(completion(4, 5, 0, 48, 48), Ok(48));
        assert!(completion(4, 4, 0, 1, 48).is_err());
        assert!(completion(4, 6, 0, 1, 48).is_err());
        assert!(completion(4, 5, 1, 1, 48).is_err());
        assert!(completion(4, 5, 0, 0, 48).is_err());
        assert!(completion(4, 5, 0, 49, 48).is_err());
    }
}
