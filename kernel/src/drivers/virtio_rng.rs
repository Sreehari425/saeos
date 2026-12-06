//! Polled modern VirtIO PCI entropy device. The device owns the DMA buffer
//! between publication in the available ring and a matching used entry.

const MAX_SEED: usize = 48;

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
    use super::{MAX_SEED, completion};
    use crate::drivers::pci::device::PciDevice;
    use crate::drivers::virtio_pci::{Transport, read, write};
    use crate::mm::dma::{DmaBuffer, DmaConstraints};
    use crate::random::wipe;
    use crate::sync::IrqSpinMutex;

    // One descriptor, one entry in each ring. Align used entries to 4 bytes.
    const DESC: u64 = 0;
    const AVAIL: u64 = 16;
    const USED: u64 = 24;
    const DATA: u64 = 64;

    struct Device {
        transport: Transport,
        notify: u64,
        dma: DmaBuffer,
        used_index: u16,
        pending: Option<(usize, u64)>,
    }

    static DEVICE: IrqSpinMutex<Option<Device>> = IrqSpinMutex::new(None);

    pub fn matches(device: &PciDevice) -> bool {
        device.vendor == 0x1af4 && device.device_id == 0x1044
    }

    pub fn probe(device: &PciDevice) -> Result<(), &'static str> {
        let mut slot = DEVICE.lock();
        if slot.is_some() {
            return Err("only one VirtIO entropy device is supported");
        }
        let transport = Transport::open(device)?;
        match initialize(device, transport) {
            Ok(device) => {
                device.transport.start();
                *slot = Some(device);
                Ok(())
            }
            Err(error) => {
                transport.mark_failed();
                Err(error)
            }
        }
    }

    fn initialize(device: &PciDevice, mut transport: Transport) -> Result<Device, &'static str> {
        transport.negotiate_version_1()?;
        let notify = transport.select_queue(device, 0, 1)?;
        let dma = transport
            .alloc_dma(DATA as usize + MAX_SEED, DmaConstraints::BELOW_4G)
            .map_err(|_| "could not allocate VirtIO entropy DMA buffer")?;
        let phys = dma.device_address().0;
        write(dma.as_ptr() as u64, AVAIL, 1u16); // VRING_AVAIL_F_NO_INTERRUPT
        dma.sync_for_device();
        transport.enable_queue(phys + DESC, phys + AVAIL, phys + USED);
        Ok(Device {
            transport,
            notify,
            dma,
            used_index: 0,
            pending: None,
        })
    }

    impl Device {
        fn poll(&mut self, output: &mut [u8]) -> Result<usize, &'static str> {
            if !self.transport.ready() {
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
            if self.transport.stop() {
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
    use crate::pci::{
        config::{Address, ConfigSpace},
        device::{Bar, PciDevice},
    };
    use crate::virtio_pci::{CAP_COMMON, CAP_NOTIFY, CAP_VENDOR, layout, notification_offset};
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
            bridge_buses: None,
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
