//! QEMU's 82540EM, using legacy descriptors without interrupts or offloads.

use crate::drivers::pci::{self, Enable, MappedBar, device::PciDevice};
use crate::mm::dma::{DmaBuffer, DmaConstraints};
use crate::net::EthernetDevice;
use crate::net::wire::{MAX_FRAME, Mac};
use core::ptr::{read_volatile, write_volatile};

const CTRL: u64 = 0x0000;
const STATUS: u64 = 0x0008;
const IMC: u64 = 0x00d8;
const RCTL: u64 = 0x0100;
const TCTL: u64 = 0x0400;
const TIPG: u64 = 0x0410;
const RDBAL: u64 = 0x2800;
const RDT: u64 = 0x2818;
const TDBAL: u64 = 0x3800;
const TDT: u64 = 0x3818;
const RAL: u64 = 0x5400;
const RAH: u64 = 0x5404;

const SLOTS: usize = 32;
const DESC: usize = 16;
const BUFFER: usize = 2048;
const DD: u8 = 1;

struct Device {
    base: u64,
    mac: Mac,
    rx: DmaBuffer,
    tx: DmaBuffer,
    rx_data: DmaBuffer,
    tx_data: DmaBuffer,
    rx_next: usize,
    tx_next: usize,
    rx_discarding: bool,
}

fn read(base: u64, offset: u64) -> u32 {
    // BAR0 is uncached and the register offsets are aligned and in range.
    unsafe { read_volatile((base + offset) as *const u32) }
}

fn write(base: u64, offset: u64, value: u32) {
    unsafe { write_volatile((base + offset) as *mut u32, value) }
}

pub fn matches(device: &PciDevice) -> bool {
    device.vendor == 0x8086 && device.device_id == 0x100e
}

pub fn probe(device: &PciDevice) -> Result<(), &'static str> {
    crate::net::attach(|| initialize(device))
}

fn initialize(device: &PciDevice) -> Result<Device, &'static str> {
    let MappedBar::Memory {
        address: base,
        size,
    } = pci::map_bar(device, 0)?
    else {
        return Err("E1000 BAR0 is not MMIO");
    };
    if size < RAH + 4 {
        return Err("E1000 BAR0 is too small");
    }
    pci::enable(
        device,
        Enable {
            memory: true,
            ..Enable::default()
        },
    );
    write(base, IMC, u32::MAX);
    write(base, CTRL, read(base, CTRL) | (1 << 26));
    let mut reset_done = false;
    for _ in 0..100_000 {
        if read(base, CTRL) & (1 << 26) == 0 {
            reset_done = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !reset_done {
        return Err("E1000 reset timed out");
    }
    write(base, IMC, u32::MAX);
    let low = read(base, RAL).to_le_bytes();
    let high = read(base, RAH).to_le_bytes();
    let mac = [low[0], low[1], low[2], low[3], high[0], high[1]];
    if mac == [0; 6] || mac[0] & 1 != 0 {
        return Err("E1000 has no valid unicast MAC address");
    }
    let dma = |size| {
        DmaBuffer::new_for_device(device.address, size, DmaConstraints::BELOW_4G)
            .map_err(|_| "could not allocate E1000 DMA memory")
    };
    let dma_data = |size| {
        DmaBuffer::new_scatter_for_device(device.address, size, DmaConstraints::BELOW_4G)
            .map_err(|_| "could not allocate E1000 DMA memory")
    };
    let mut nic = Device {
        base,
        mac,
        rx: dma(SLOTS * DESC)?,
        tx: dma(SLOTS * DESC)?,
        rx_data: dma_data(SLOTS * BUFFER)?,
        tx_data: dma_data(SLOTS * BUFFER)?,
        rx_next: 0,
        tx_next: 0,
        rx_discarding: false,
    };
    for index in 0..SLOTS {
        let offset = index * DESC;
        let data_offset = (index * BUFFER) as u64;
        nic.rx.as_mut_slice()[offset..offset + 8]
            .copy_from_slice(&(nic.rx_data.device_address().0 + data_offset).to_le_bytes());
        nic.tx.as_mut_slice()[offset..offset + 8]
            .copy_from_slice(&(nic.tx_data.device_address().0 + data_offset).to_le_bytes());
        nic.tx.as_mut_slice()[offset + 12] = DD;
    }
    nic.rx.sync_for_device();
    nic.tx.sync_for_device();

    // All fallible initialization is done before enabling bus mastering or the rings.
    pci::enable(
        device,
        Enable {
            memory: true,
            bus_master: true,
            io: false,
        },
    );
    write(base, CTRL, read(base, CTRL) | (1 << 6)); // Set Link Up
    write(base, RAH, u32::from_le_bytes(high) | (1 << 31));
    nic.configure_ring(RDBAL, &nic.rx);
    nic.configure_ring(TDBAL, &nic.tx);
    write(base, RDT, (SLOTS - 1) as u32);
    write(base, TDT, 0);
    write(base, TIPG, 10 | (8 << 10) | (6 << 20));
    write(base, TCTL, (1 << 1) | (1 << 3) | (16 << 4) | (64 << 12));
    // 2048-byte buffers, broadcast accepted, strip the Ethernet CRC.
    write(base, RCTL, (1 << 1) | (1 << 15) | (1 << 26));
    Ok(nic)
}

impl Device {
    fn configure_ring(&self, register: u64, buffer: &DmaBuffer) {
        let address = buffer.device_address().0;
        write(self.base, register, address as u32);
        write(self.base, register + 4, (address >> 32) as u32);
        write(self.base, register + 8, buffer.len() as u32);
        write(self.base, register + 0x10, 0);
    }
}

impl EthernetDevice for Device {
    fn mac(&self) -> Mac {
        self.mac
    }

    fn link_up(&self) -> bool {
        read(self.base, STATUS) & 2 != 0
    }

    /// Poll one descriptor. A discarded frame is reported as a length of zero.
    fn receive(&mut self, out: &mut [u8; MAX_FRAME]) -> Option<usize> {
        let index = self.rx_next;
        // The descriptor fields are DMA memory and are accessed only through raw
        // pointers. DD transfers ownership of the descriptor and packet to the CPU.
        let descriptor = unsafe { self.rx.as_ptr().add(index * DESC) };
        let status = unsafe { read_volatile(descriptor.add(12)) };
        if status & DD == 0 {
            return None;
        }
        self.rx.sync_for_cpu();
        let len = usize::from(u16::from_le(unsafe {
            read_volatile(descriptor.add(8).cast::<u16>())
        }));
        let errors = unsafe { read_volatile(descriptor.add(13)) };
        let last = status & 2 != 0;
        let copied =
            if last && !self.rx_discarding && errors == 0 && (14..=MAX_FRAME).contains(&len) {
                self.rx_data.sync_for_cpu();
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        self.rx_data.as_ptr().add(index * BUFFER),
                        out.as_mut_ptr(),
                        len,
                    )
                };
                len
            } else {
                0
            };
        self.rx_discarding = !last;
        unsafe { write_volatile(descriptor.add(12), 0) };
        self.rx.sync_for_device();
        write(self.base, RDT, index as u32);
        self.rx_next = (index + 1) % SLOTS;
        Some(copied)
    }

    fn transmit(&mut self, frame: &[u8]) -> bool {
        if !(14..=MAX_FRAME).contains(&frame.len()) {
            return false;
        }
        let index = self.tx_next;
        let next = (index + 1) % SLOTS;
        if next == read(self.base, TDBAL + 0x10) as usize {
            return false;
        }
        let descriptor = unsafe { self.tx.as_ptr().add(index * DESC) };
        if unsafe { read_volatile(descriptor.add(12)) } & DD == 0 {
            return false;
        }
        self.tx.sync_for_cpu();
        unsafe {
            core::ptr::copy_nonoverlapping(
                frame.as_ptr(),
                self.tx_data.as_ptr().add(index * BUFFER),
                frame.len(),
            );
            // EOP, insert FCS, report status. Zero the remaining descriptor fields.
            write_volatile(
                descriptor.add(8).cast::<u32>(),
                (frame.len() as u32 | (0x0b << 24)).to_le(),
            );
            write_volatile(descriptor.add(12).cast::<u32>(), 0);
        }
        self.tx_data.sync_for_device();
        self.tx.sync_for_device();
        write(self.base, TDT, next as u32);
        self.tx_next = next;
        true
    }
}
