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

fn checked_region(
    config: &dyn ConfigSpace,
    device: &PciDevice,
    offset: u8,
    min_cap_len: u8,
    min_region_len: u32,
    alignment: u64,
) -> Result<Region, &'static str> {
    let cap_len = config.read8(device.address, offset + 2);
    if cap_len < min_cap_len || u16::from(offset) + u16::from(cap_len) > 256 {
        return Err("truncated VirtIO PCI capability");
    }
    let region = Region {
        bar: usize::from(config.read8(device.address, offset + 4)),
        offset: config.read32(device.address, offset + 8),
        length: config.read32(device.address, offset + 12),
    };
    let Some(Some(Bar::Memory { address, size, .. })) = device.bars.get(region.bar) else {
        return Err("VirtIO PCI capability needs a memory BAR");
    };
    if region.length < min_region_len
        || address
            .checked_add(u64::from(region.offset))
            .is_none_or(|start| !start.is_multiple_of(alignment))
        || u64::from(region.offset) + u64::from(region.length) > *size
        || address.checked_add(*size).is_none()
    {
        return Err("invalid VirtIO PCI capability range");
    }
    Ok(region)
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
        let region = match kind {
            CAP_COMMON => checked_region(config, device, offset, 16, 56, 4)?,
            CAP_NOTIFY => checked_region(config, device, offset, 20, 2, 2)?,
            _ => continue,
        };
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
        access_platform: bool,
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
                access_platform: false,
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

        #[cfg(feature = "virtio-rng")]
        pub(crate) fn negotiate_version_1(&mut self) -> Result<(), &'static str> {
            self.negotiate_features(0).map(|_| ())
        }

        /// Require VERSION_1, accept `VIRTIO_F_ACCESS_PLATFORM` (bit 33) when
        /// offered (so QEMU `iommu_platform=on` routes DMA through the IOMMU),
        /// and accept the offered subset of low-bank features.
        pub(crate) fn negotiate_features(&mut self, optional: u32) -> Result<u32, &'static str> {
            const F_VERSION_1: u32 = 1 << 0;
            const F_ACCESS_PLATFORM: u32 = 1 << 1;

            let common = self.common;
            write(common, 0x14, ACKNOWLEDGE);
            write(common, 0x14, ACKNOWLEDGE | DRIVER);
            write(common, 0x00, 1u32);
            let high_offered = read::<u32>(common, 0x04);
            if high_offered & F_VERSION_1 == 0 {
                return Err("VirtIO device lacks VERSION_1");
            }
            let high_accepted = F_VERSION_1 | (high_offered & F_ACCESS_PLATFORM);
            let accepted = if optional == 0 {
                0
            } else {
                write(common, 0x00, 0u32);
                read::<u32>(common, 0x04) & optional
            };
            write(common, 0x08, 0u32);
            write(common, 0x0c, accepted);
            write(common, 0x08, 1u32);
            write(common, 0x0c, high_accepted);
            write(common, 0x14, ACKNOWLEDGE | DRIVER | FEATURES_OK);
            if read::<u8>(common, 0x14) & FEATURES_OK == 0 {
                return Err("VirtIO device rejected features");
            }
            self.access_platform = high_accepted & F_ACCESS_PLATFORM != 0;
            Ok(accepted)
        }

        pub(crate) fn uses_iommu(self) -> bool {
            self.access_platform
        }

        /// Allocate a DMA buffer using the IOMMU when `VIRTIO_F_ACCESS_PLATFORM`
        /// was negotiated, or direct physical memory when the device bypasses it.
        pub(crate) fn alloc_dma(
            self,
            len: usize,
            constraints: crate::mm::dma::DmaConstraints,
        ) -> Result<crate::mm::dma::DmaBuffer, crate::mm::dma::DmaError> {
            if self.access_platform {
                crate::mm::dma::DmaBuffer::new_for_device(self.address, len, constraints)
            } else {
                crate::mm::dma::DmaBuffer::new(len, constraints)
            }
        }

        /// Allocate a scatter-gather DMA buffer when `VIRTIO_F_ACCESS_PLATFORM`
        /// is active under a strict IOMMU (falling back to a contiguous buffer
        /// otherwise).
        #[allow(dead_code)]
        pub(crate) fn alloc_dma_scatter(
            self,
            len: usize,
            constraints: crate::mm::dma::DmaConstraints,
        ) -> Result<crate::mm::dma::DmaBuffer, crate::mm::dma::DmaError> {
            if self.access_platform {
                crate::mm::dma::DmaBuffer::new_scatter_for_device(self.address, len, constraints)
            } else {
                crate::mm::dma::DmaBuffer::new(len, constraints)
            }
        }

        #[allow(dead_code)]
        pub(crate) fn read_config_u16(
            self,
            device: &PciDevice,
            field: u32,
        ) -> Result<u16, &'static str> {
            let aligned = field & !3;
            let shift = (field & 3) * 8;
            if field & 1 != 0 {
                return Err("unaligned VirtIO u16 config field");
            }
            let word = self.read_config_u32(device, aligned)?;
            Ok(((word >> shift) & 0xffff) as u16)
        }

        #[allow(dead_code)]
        pub(crate) fn read_config_u32(
            self,
            device: &PciDevice,
            field: u32,
        ) -> Result<u32, &'static str> {
            let base = self.config_u32_address(device, field)?;
            for _ in 0..64 {
                let before = read::<u8>(self.common, 0x15);
                let value = read::<u32>(base, 0);
                if before == read::<u8>(self.common, 0x15) {
                    return Ok(value);
                }
            }
            Err("VirtIO device configuration did not stabilize")
        }

        #[allow(dead_code)]
        pub(crate) fn read_config_u64(
            self,
            device: &PciDevice,
            field: u32,
        ) -> Result<u64, &'static str> {
            let low_addr = self.config_u32_address(device, field)?;
            let high_addr = self.config_u32_address(device, field + 4)?;
            for _ in 0..64 {
                let before = read::<u8>(self.common, 0x15);
                let low = read::<u32>(low_addr, 0);
                let high = read::<u32>(high_addr, 0);
                if before == read::<u8>(self.common, 0x15) {
                    return Ok(u64::from(low) | (u64::from(high) << 32));
                }
            }
            Err("VirtIO device configuration did not stabilize")
        }

        #[allow(dead_code)]
        pub(crate) fn config_u32_address(
            self,
            device: &PciDevice,
            field: u32,
        ) -> Result<u64, &'static str> {
            use super::{CAP_VENDOR, checked_region};
            const CAP_DEVICE: u8 = 4;

            let config = pci::config_space();
            let mut region = None;
            for &(id, offset) in &device.capabilities {
                // `open` already validated all vendor capability offsets.
                if id == CAP_VENDOR
                    && config.read8(device.address, offset + 3) == CAP_DEVICE
                    && region
                        .replace(checked_region(config, device, offset, 16, 4, 4)?)
                        .is_some()
                {
                    return Err("duplicate VirtIO device capability");
                }
            }
            let region = region.ok_or("missing VirtIO device capability")?;
            if !field.is_multiple_of(4)
                || field.checked_add(4).is_none_or(|end| end > region.length)
            {
                return Err("VirtIO device configuration field outside capability");
            }
            let offset = region
                .offset
                .checked_add(field)
                .ok_or("VirtIO device configuration offset overflow")?;
            map_region(device, region.bar, offset, 4)
        }

        #[allow(dead_code)]
        pub(crate) fn queue_max_size(self, index: u16) -> Result<u16, &'static str> {
            if index >= read::<u16>(self.common, 0x12) {
                return Err("VirtIO request queue missing");
            }
            write(self.common, 0x16, index);
            let max_size = read::<u16>(self.common, 0x18);
            if max_size == 0 {
                return Err("VirtIO queue unavailable");
            }
            Ok(max_size)
        }

        #[allow(dead_code)]
        pub(crate) fn set_msix_config_vector(self, vector: u16) -> Result<(), &'static str> {
            write(self.common, 0x10, vector);
            if read::<u16>(self.common, 0x10) == 0xffff && vector != 0xffff {
                return Err("VirtIO device rejected MSI-X config vector");
            }
            Ok(())
        }

        #[allow(dead_code)]
        pub(crate) fn set_queue_msix_vector(
            self,
            index: u16,
            vector: u16,
        ) -> Result<(), &'static str> {
            write(self.common, 0x16, index);
            write(self.common, 0x1a, vector);
            if read::<u16>(self.common, 0x1a) == 0xffff && vector != 0xffff {
                return Err("VirtIO device rejected queue MSI-X vector");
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
