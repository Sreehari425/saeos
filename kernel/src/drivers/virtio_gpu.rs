//! One scanout per modern VirtIO-GPU PCI adapter, separate from the console.

mod protocol;
#[cfg(feature = "virtio-gpu-virgl")]
mod virgl;

use super::fb::{self, Display, Mode, PixelOrder, Rect};
use super::pci::device::PciDevice;
use super::virtio_pci::{Transport, read, write};
use crate::fs::{Errno, FsResult};
use crate::mm::dma::{DmaBuffer, DmaConstraints};
use alloc::boxed::Box;
use protocol::{Completion, FENCE, HEADER_SIZE, Response};

const CONTROL_QUEUE: u16 = 0;
const DESC: u64 = 0;
const AVAIL: u64 = 32;
const USED: u64 = 44;
const REQUEST: u64 = 72;
const MAX_REQUEST: u32 = 4096;
const MAX_RESPONSE: u32 = 4096;
const RESPONSE: u64 = REQUEST + MAX_REQUEST as u64;

const GET_DISPLAY_INFO: u32 = 0x0100;
const RESOURCE_CREATE_2D: u32 = 0x0101;
const SET_SCANOUT: u32 = 0x0103;
const RESOURCE_FLUSH: u32 = 0x0104;
const TRANSFER_TO_HOST_2D: u32 = 0x0105;
const RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const OK_NODATA: Response = Response::new(0x1100, 0);
const OK_DISPLAY_INFO: Response = Response::new(0x1101, 16 * 24);
const SCANOUT_RESOURCE: u32 = 1;
const B8G8R8X8_UNORM: u32 = 2;
const F_VIRGL: u32 = 1 << 0;
const MAX_PIXELS: usize = 4096 * 4096;

struct ControlQueue {
    transport: Transport,
    notify: u64,
    ring: DmaBuffer,
    used_index: u16,
    fence_id: u64,
    virgl: bool,
    #[cfg(feature = "user-test")]
    truncate_next: bool,
}

impl ControlQueue {
    fn start(device: &PciDevice) -> Result<Self, &'static str> {
        let transport = Transport::open(device)?;
        let ring = DmaBuffer::new(
            RESPONSE as usize + MAX_RESPONSE as usize,
            DmaConstraints::BELOW_4G,
        )
        .map_err(|_| "could not allocate VirtIO GPU queue")?;
        let optional = if cfg!(feature = "virtio-gpu-virgl") {
            F_VIRGL
        } else {
            0
        };
        let accepted = transport
            .negotiate_features(optional)
            .inspect_err(|_| transport.mark_failed())?;
        let notify = transport
            .select_queue(device, CONTROL_QUEUE, 2)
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
            virgl: accepted & F_VIRGL != 0,
            #[cfg(feature = "user-test")]
            truncate_next: false,
        })
    }

    fn command(&mut self, command: u32, data: &[u32]) -> Result<(), &'static str> {
        self.request(command, 0, data, OK_NODATA).map(|_| ())
    }

    fn request(
        &mut self,
        command: u32,
        context: u32,
        data: &[u32],
        response: Response,
    ) -> Result<&[u8], &'static str> {
        if !self.transport.ready() {
            return Err("VirtIO GPU is no longer ready");
        }
        if data.len() > ((MAX_REQUEST - HEADER_SIZE) / 4) as usize
            || !(HEADER_SIZE..=MAX_RESPONSE).contains(&response.size)
        {
            return Err("VirtIO GPU control message exceeds buffer");
        }
        let base = self.ring.as_ptr() as u64;
        let phys = self.ring.device_address().0;
        self.fence_id = self.fence_id.wrapping_add(1);

        write(base, REQUEST, command);
        write(base, REQUEST + 4, FENCE);
        write(base, REQUEST + 8, self.fence_id);
        write(base, REQUEST + 16, context);
        write(base, REQUEST + 20, 0u32); // ring index and padding
        for (i, &word) in data.iter().enumerate() {
            write(base, REQUEST + u64::from(HEADER_SIZE) + i as u64 * 4, word);
        }

        write(base, DESC, phys + REQUEST);
        write(base, DESC + 8, HEADER_SIZE + data.len() as u32 * 4);
        write(base, DESC + 12, 1u16); // VRING_DESC_F_NEXT
        write(base, DESC + 14, 1u16);
        write(base, DESC + 16, phys + RESPONSE);
        write(base, DESC + 24, response.size);
        write(base, DESC + 28, 2u16); // VRING_DESC_F_WRITE

        let next_used = self.used_index.wrapping_add(1);
        write(base, AVAIL + 4 + u64::from(self.used_index % 2) * 2, 0u16);
        self.ring.sync_for_device();
        write(base, AVAIL + 2, next_used);
        self.ring.sync_for_device();
        write(self.notify, 0, CONTROL_QUEUE);

        // A 3D backend can signal the fence asynchronously on a host timer.
        let (timeout, polls) = if self.virgl {
            (1_000_000_000, 32_000_000)
        } else {
            (100_000_000, 1_000_000)
        };
        let deadline = crate::time::now_ns().saturating_add(timeout);
        // Also bound polling when timekeeping has no advancing interrupt source.
        for _ in 0..polls {
            let reported = read::<u16>(base, USED + 2);
            if reported != self.used_index {
                self.ring.sync_for_cpu();
                let entry = USED + 4 + u64::from(self.used_index % 2) * 8;
                if reported != next_used {
                    return Err("invalid VirtIO GPU used index");
                }
                let len = read::<u32>(base, entry + 4);
                #[cfg(feature = "user-test")]
                let len = if core::mem::take(&mut self.truncate_next) {
                    HEADER_SIZE - 1
                } else {
                    len
                };
                Completion {
                    descriptor: read(base, entry),
                    len,
                    kind: read(base, RESPONSE),
                    flags: read(base, RESPONSE + 4),
                    fence: read(base, RESPONSE + 8),
                    context: read(base, RESPONSE + 16),
                }
                .validate(response, self.fence_id, context)?;
                self.used_index = next_used;
                let start = RESPONSE as usize + HEADER_SIZE as usize;
                return Ok(&self.ring.as_slice()[start..RESPONSE as usize + len as usize]);
            }
            if crate::time::now_ns() >= deadline {
                break;
            }
            core::hint::spin_loop();
        }
        Err("VirtIO GPU control request timed out or device stopped")
    }

    fn attach_backing(&mut self, resource: u32, backing: &DmaBuffer) -> Result<(), &'static str> {
        let address = backing.device_address().0;
        backing.sync_for_device();
        self.command(
            RESOURCE_ATTACH_BACKING,
            &[
                resource,
                1,
                address as u32,
                (address >> 32) as u32,
                backing.len() as u32,
                0,
            ],
        )
    }

    fn scanout_size(&mut self) -> Result<(usize, usize), &'static str> {
        let display = self.request(GET_DISPLAY_INFO, 0, &[], OK_DISPLAY_INFO)?;
        let mode = |offset| u32::from_le_bytes(display[offset..offset + 4].try_into().unwrap());
        let width = mode(8) as usize;
        let height = mode(12) as usize;
        if mode(16) == 0 || width == 0 || height == 0 {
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
    #[cfg(feature = "virtio-gpu-virgl")]
    virgl_available: bool,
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
            #[cfg(feature = "virtio-gpu-virgl")]
            virgl_available: false,
        };
        gpu.configure_scanout(width as u32, height as u32)?;
        #[cfg(feature = "virtio-gpu-virgl")]
        {
            let queue = gpu.control.as_mut().unwrap();
            gpu.virgl_available = queue.virgl && virgl::discover(queue, device)?;
        }
        Ok(gpu)
    }

    fn configure_scanout(&mut self, width: u32, height: u32) -> Result<(), &'static str> {
        let queue = self.control.as_mut().unwrap();
        queue.command(
            RESOURCE_CREATE_2D,
            &[SCANOUT_RESOURCE, B8G8R8X8_UNORM, width, height],
        )?;
        let backing = self.backing.as_ref().unwrap();
        queue.attach_backing(SCANOUT_RESOURCE, backing)?;
        queue.command(SET_SCANOUT, &[0, 0, width, height, 0, SCANOUT_RESOURCE])?;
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
                SCANOUT_RESOURCE,
                0,
            ],
        )?;
        backing.sync_for_cpu();
        queue.command(RESOURCE_FLUSH, &[x, y, width, height, SCANOUT_RESOURCE, 0])
    }

    fn stop(control: ControlQueue, backing: Option<DmaBuffer>) -> bool {
        let stopped = control.transport.stop();
        if !stopped {
            core::mem::forget(control.ring);
            core::mem::forget(backing);
        }
        stopped
    }

    fn stop_adapter(&mut self) -> bool {
        match self.control.take() {
            Some(control) => Self::stop(control, self.backing.take()),
            None => true,
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.stop_adapter();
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

    #[cfg(feature = "virtio-gpu-virgl")]
    fn render_driver(&self) -> Option<&'static str> {
        (self.virgl_available && self.control.is_some()).then_some("VirGL")
    }

    fn present(&mut self, rect: Rect) -> FsResult<()> {
        if self.control.is_none() {
            return Err(Errno::EIO);
        }
        if let Err(error) = self.submit(rect) {
            self.stop_adapter();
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
    let gpu = Gpu::initialize(device)?;
    #[cfg(feature = "user-test")]
    let gpu = {
        let mut gpu = gpu;
        let params = crate::cmdline::params();
        #[cfg(feature = "virtio-gpu-virgl")]
        if params.flag("saeos.test.virgl") && gpu.virgl_available {
            virgl::check_offscreen(&mut gpu)?;
            crate::serial_println!("virgl: {} red and green readbacks PASS", device.address);
        }
        if params.get("saeos.test.fb-fail").and_then(fb::parse_address) == Some(device.address) {
            gpu.control.as_mut().unwrap().truncate_next = true;
        }
        gpu
    };
    fb::register(Some(device.address), Box::new(gpu))
        .then_some(())
        .ok_or("duplicate VirtIO GPU display")
}
