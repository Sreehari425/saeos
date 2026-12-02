//! One native VirtIO-GPU 2D scanout, separate from the VGA/GOP console.

use super::fb::{self, Display, Mode, PixelOrder, Rect};
use super::pci::device::PciDevice;
use super::virtio_pci::{Transport, read, write};
use crate::fs::{Errno, FsResult};
use crate::mm::dma::{DmaBuffer, DmaConstraints};
use alloc::boxed::Box;

const CONTROL_QUEUE: u16 = 0;
const DESC: u64 = 0;
const AVAIL: u64 = 32;
const USED: u64 = 44;
const REQUEST: u64 = 72;
const RESPONSE: u64 = 128;
const HEADER_SIZE: u32 = 24;
const DISPLAY_INFO_SIZE: u32 = HEADER_SIZE + 16 * 24;

const GET_DISPLAY_INFO: u32 = 0x0100;
const RESOURCE_CREATE_2D: u32 = 0x0101;
const SET_SCANOUT: u32 = 0x0103;
const RESOURCE_FLUSH: u32 = 0x0104;
const TRANSFER_TO_HOST_2D: u32 = 0x0105;
const RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const OK_NODATA: u32 = 0x1100;
const OK_DISPLAY_INFO: u32 = 0x1101;
const FENCE: u32 = 1;
const RESOURCE: u32 = 1;
const B8G8R8X8_UNORM: u32 = 2;
const MAX_PIXELS: usize = 4096 * 4096;

struct ControlQueue {
    transport: Transport,
    notify: u64,
    ring: DmaBuffer,
    used_index: u16,
    fence_id: u64,
}

impl ControlQueue {
    fn start(device: &PciDevice) -> Result<Self, &'static str> {
        let transport = Transport::open(device)?;
        let ring = DmaBuffer::new(
            RESPONSE as usize + DISPLAY_INFO_SIZE as usize,
            DmaConstraints::BELOW_4G,
        )
        .map_err(|_| "could not allocate VirtIO GPU queue")?;
        let notify = transport
            .negotiate_version_1()
            .and_then(|()| transport.select_queue(device, CONTROL_QUEUE, 2))
            .inspect_err(|_| transport.mark_failed())?;
        write(ring.as_ptr() as u64, AVAIL, 1u16); // VRING_AVAIL_F_NO_INTERRUPT
        ring.sync_for_device();
        let phys = ring.device_address().0;
        transport.enable_queue(phys + DESC, phys + AVAIL, phys + USED);
        transport.start();
        Ok(Self {
            transport,
            notify,
            ring,
            used_index: 0,
            fence_id: 0,
        })
    }

    fn command(&mut self, command: u32, data: &[u32]) -> Result<(), &'static str> {
        if !self.transport.ready() {
            return Err("VirtIO GPU is no longer ready");
        }
        let (response_type, response_size) = if command == GET_DISPLAY_INFO {
            (OK_DISPLAY_INFO, DISPLAY_INFO_SIZE)
        } else {
            (OK_NODATA, HEADER_SIZE)
        };
        let base = self.ring.as_ptr() as u64;
        let phys = self.ring.device_address().0;
        self.fence_id = self.fence_id.wrapping_add(1);

        debug_assert!(REQUEST + u64::from(HEADER_SIZE) + data.len() as u64 * 4 <= RESPONSE);
        write(base, REQUEST, command);
        write(base, REQUEST + 4, FENCE);
        write(base, REQUEST + 8, self.fence_id);
        for (i, &word) in data.iter().enumerate() {
            write(base, REQUEST + u64::from(HEADER_SIZE) + i as u64 * 4, word);
        }

        write(base, DESC, phys + REQUEST);
        write(base, DESC + 8, HEADER_SIZE + data.len() as u32 * 4);
        write(base, DESC + 12, 1u16); // VRING_DESC_F_NEXT
        write(base, DESC + 14, 1u16);
        write(base, DESC + 16, phys + RESPONSE);
        write(base, DESC + 24, response_size);
        write(base, DESC + 28, 2u16); // VRING_DESC_F_WRITE

        let next_used = self.used_index.wrapping_add(1);
        write(base, AVAIL + 4 + u64::from(self.used_index % 2) * 2, 0u16);
        self.ring.sync_for_device();
        write(base, AVAIL + 2, next_used);
        self.ring.sync_for_device();
        write(self.notify, 0, CONTROL_QUEUE);

        let deadline = crate::time::now_ns().saturating_add(100_000_000);
        // Also bound polling when timekeeping has no advancing interrupt source.
        for _ in 0..1_000_000 {
            let reported = read::<u16>(base, USED + 2);
            if reported != self.used_index {
                self.ring.sync_for_cpu();
                let entry = USED + 4 + u64::from(self.used_index % 2) * 8;
                if reported != next_used
                    || read::<u32>(base, entry) != 0
                    || read::<u32>(base, entry + 4) != response_size
                    || read::<u32>(base, RESPONSE) != response_type
                    || read::<u32>(base, RESPONSE + 4) != FENCE
                    || read::<u64>(base, RESPONSE + 8) != self.fence_id
                {
                    return Err("invalid VirtIO GPU control response");
                }
                self.used_index = next_used;
                return Ok(());
            }
            if crate::time::now_ns() >= deadline {
                break;
            }
            core::hint::spin_loop();
        }
        Err("VirtIO GPU control request timed out or device stopped")
    }

    fn scanout_size(&mut self) -> Result<(usize, usize), &'static str> {
        self.command(GET_DISPLAY_INFO, &[])?;
        let base = self.ring.as_ptr() as u64;
        let mode = RESPONSE + u64::from(HEADER_SIZE);
        let width = read::<u32>(base, mode + 8) as usize;
        let height = read::<u32>(base, mode + 12) as usize;
        if read::<u32>(base, mode + 16) == 0 || width == 0 || height == 0 {
            return Ok((1024, 768));
        }
        if width
            .checked_mul(height)
            .is_none_or(|pixels| pixels > MAX_PIXELS)
        {
            return Err("VirtIO GPU scanout is too large");
        }
        Ok((width, height))
    }
}

struct Gpu {
    // These two device-visible allocations must stay alive until reset.
    control: Option<ControlQueue>,
    backing: Option<DmaBuffer>,
    // Pinned for the life of a registered display, including when all fds close.
    staging: DmaBuffer,
    mode: Mode,
}

impl Gpu {
    fn initialize(device: &PciDevice) -> Result<Self, &'static str> {
        let mut control = ControlQueue::start(device)?;
        let memory = (|| {
            let (width, height) = control.scanout_size()?;
            let size = width * height * 4;
            let staging = DmaBuffer::new(size, DmaConstraints::BELOW_4G)
                .map_err(|_| "could not allocate VirtIO GPU staging pixels")?;
            let backing = DmaBuffer::new(size, DmaConstraints::BELOW_4G)
                .map_err(|_| "could not allocate VirtIO GPU resource backing")?;
            Ok((width, height, staging, backing))
        })();
        let (width, height, staging, backing) = match memory {
            Ok(memory) => memory,
            Err(error) => {
                Self::stop(control, None);
                return Err(error);
            }
        };
        let mode = Mode {
            physical: staging.device_address().0,
            mapped: staging.as_ptr() as u64,
            width,
            height,
            stride: width * 4,
            order: PixelOrder::Bgrx,
            write_combining: false,
        };
        let mut gpu = Self {
            control: Some(control),
            backing: Some(backing),
            staging,
            mode,
        };
        gpu.configure_scanout(width as u32, height as u32)?;
        Ok(gpu)
    }

    fn configure_scanout(&mut self, width: u32, height: u32) -> Result<(), &'static str> {
        let queue = self.control.as_mut().unwrap();
        queue.command(
            RESOURCE_CREATE_2D,
            &[RESOURCE, B8G8R8X8_UNORM, width, height],
        )?;
        let backing = self.backing.as_ref().unwrap();
        let address = backing.device_address().0;
        backing.sync_for_device();
        queue.command(
            RESOURCE_ATTACH_BACKING,
            &[
                RESOURCE,
                1,
                address as u32,
                (address >> 32) as u32,
                backing.len() as u32,
                0,
            ],
        )?;
        queue.command(SET_SCANOUT, &[0, 0, width, height, 0, RESOURCE])?;
        self.submit(Rect {
            x: 0,
            y: 0,
            width: width as usize,
            height: height as usize,
        })
    }

    fn submit(&mut self, rect: Rect) -> Result<(), &'static str> {
        let queue = self.control.as_mut().ok_or("VirtIO GPU is stopped")?;
        let backing = self.backing.as_mut().unwrap();
        let start = rect.y * self.mode.stride + rect.x * 4;
        let row_bytes = rect.width * 4;
        for row in 0..rect.height {
            let offset = start + row * self.mode.stride;
            // Read the shared mapping through raw pointers. A caller that
            // changes it during presentation may tear its own frame. Only
            // the kernel writes the separate device backing.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    self.staging.as_ptr().add(offset),
                    backing.as_ptr().add(offset),
                    row_bytes,
                );
            }
        }
        backing.sync_for_device();
        let [x, y, width, height] = [
            rect.x as u32,
            rect.y as u32,
            rect.width as u32,
            rect.height as u32,
        ];
        let start = start as u64;
        queue.command(
            TRANSFER_TO_HOST_2D,
            &[
                x,
                y,
                width,
                height,
                start as u32,
                (start >> 32) as u32,
                RESOURCE,
                0,
            ],
        )?;
        backing.sync_for_cpu();
        queue.command(RESOURCE_FLUSH, &[x, y, width, height, RESOURCE, 0])
    }

    fn stop(control: ControlQueue, backing: Option<DmaBuffer>) {
        if !control.transport.stop() {
            core::mem::forget(control.ring);
            core::mem::forget(backing);
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            Self::stop(control, self.backing.take());
        }
    }
}

impl Display for Gpu {
    fn name(&self) -> &'static str {
        "VirtIO GPU"
    }

    fn mode(&self) -> Mode {
        self.mode
    }

    fn shares_console(&self) -> bool {
        false
    }

    fn present(&mut self, rect: Rect) -> FsResult<()> {
        if self.control.is_none() {
            return Err(Errno::EIO);
        }
        if let Err(error) = self.submit(rect) {
            Self::stop(self.control.take().unwrap(), self.backing.take());
            crate::kwarn!("{error}");
            return Err(Errno::EIO);
        }
        Ok(())
    }
}

pub fn matches(device: &PciDevice) -> bool {
    device.vendor == 0x1af4
        && device.device_id == 0x1050
        && device.class == 0x03
        && device.subclass == 0x80
}

pub fn probe(device: &PciDevice) -> Result<(), &'static str> {
    fb::register(Box::new(Gpu::initialize(device)?));
    Ok(())
}
