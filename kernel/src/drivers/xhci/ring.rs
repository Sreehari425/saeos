use core::ptr::{read_volatile, write_volatile};

use super::protocol::Cursor;
use super::{Result, dma};
use crate::mm::dma::DmaBuffer;

const TRB_BYTES: usize = 16;
const ENTRIES: usize = 256;

#[derive(Clone, Copy, Default)]
pub(super) struct Trb {
    pub parameter: u64,
    pub status: u32,
    pub control: u32,
}

impl Trb {
    pub fn new(kind: u32, parameter: u64, status: u32, flags: u32) -> Self {
        Self {
            parameter,
            status,
            control: (kind << 10) | flags,
        }
    }

    pub fn kind(self) -> u32 {
        (self.control >> 10) & 63
    }

    pub fn completion(self) -> u32 {
        self.status >> 24
    }

    pub fn slot(self) -> u8 {
        (self.control >> 24) as u8
    }
}

pub(super) struct Ring {
    buffer: DmaBuffer,
    cursor: Cursor,
}

impl Ring {
    pub fn new(device: crate::drivers::pci::config::Address, producer: bool) -> Result<Self> {
        Ok(Self {
            buffer: dma(device, ENTRIES * TRB_BYTES)?,
            cursor: Cursor::new(if producer { ENTRIES - 1 } else { ENTRIES }),
        })
    }

    pub fn base(&self) -> u64 {
        self.buffer.device_address().0
    }

    pub fn next_address(&self) -> u64 {
        self.base() + (self.cursor.index * TRB_BYTES) as u64
    }

    fn pointer(&self, index: usize) -> *mut u32 {
        unsafe { self.buffer.as_ptr().add(index * TRB_BYTES).cast() }
    }

    fn write(&self, index: usize, trb: Trb, cycle: bool) {
        let ptr = self.pointer(index);
        unsafe {
            write_volatile(ptr, trb.parameter as u32);
            write_volatile(ptr.add(1), (trb.parameter >> 32) as u32);
            write_volatile(ptr.add(2), trb.status);
            self.buffer.sync_for_device();
            write_volatile(ptr.add(3), trb.control | u32::from(cycle));
        }
    }

    /// Only one command or transfer is outstanding per producer ring. Publish
    /// its first cycle bit last so a device cannot consume a partial TD.
    pub fn submit<const N: usize>(&mut self, trbs: [Trb; N]) -> [u64; N] {
        let start = self.cursor.index;
        let cycle = self.cursor.cycle;
        let mut addresses = [0; N];
        for (offset, trb) in trbs.iter().copied().enumerate() {
            addresses[offset] = self.next_address();
            self.write(self.cursor.index, trb, self.cursor.cycle ^ (offset == 0));
            if let Some(old_cycle) = self.cursor.advance() {
                // A Link inside a transfer descriptor must carry Chain.
                let link = Trb::new(6, self.base(), 0, 2 | (trb.control & (1 << 4)));
                self.write(ENTRIES - 1, link, old_cycle);
            }
        }
        self.buffer.sync_for_device();
        unsafe {
            write_volatile(
                self.pointer(start).add(3),
                trbs[0].control | u32::from(cycle),
            )
        };
        self.buffer.sync_for_device();
        addresses
    }

    pub fn pop(&mut self) -> Option<Trb> {
        let ptr = self.pointer(self.cursor.index);
        let control = unsafe { read_volatile(ptr.add(3)) };
        if control & 1 != u32::from(self.cursor.cycle) {
            return None;
        }
        self.buffer.sync_for_cpu();
        let event = unsafe {
            Trb {
                parameter: u64::from(read_volatile(ptr))
                    | (u64::from(read_volatile(ptr.add(1))) << 32),
                status: read_volatile(ptr.add(2)),
                control,
            }
        };
        self.cursor.advance();
        Some(event)
    }

    pub fn describe_event_segment(&self, table: &mut DmaBuffer) {
        let bytes = table.as_mut_slice();
        bytes[..8].copy_from_slice(&self.base().to_le_bytes());
        bytes[8..12].copy_from_slice(&(ENTRIES as u32).to_le_bytes());
    }
}
