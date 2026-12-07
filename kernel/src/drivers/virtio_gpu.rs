//! Scanouts on a modern VirtIO-GPU PCI adapter, sharing one control queue.

mod protocol;
#[cfg(feature = "virtio-gpu-virgl")]
mod virgl;

use super::fb::{self, GpuDriver, Mode, PixelOrder, Rect, ScanoutUpdate};
use super::pci::device::PciDevice;
use super::virtio_pci::{Transport, read, write};
use crate::fs::{Errno, FsResult};
use crate::mm::dma::{DmaBuffer, DmaConstraints};
use alloc::boxed::Box;
use alloc::vec::Vec;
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
const RESOURCE_UNREF: u32 = 0x0102;
const SET_SCANOUT: u32 = 0x0103;
const RESOURCE_FLUSH: u32 = 0x0104;
const TRANSFER_TO_HOST_2D: u32 = 0x0105;
const RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const RESOURCE_DETACH_BACKING: u32 = 0x0107;
const OK_NODATA: Response = Response::new(0x1100, 0);
const OK_DISPLAY_INFO: Response = Response::new(0x1101, 16 * 24);
const NUM_SCANOUTS: u32 = 8;
const MAX_SCANOUTS: u32 = 16;
// ID 2 is reserved for the kernel's VirGL smoke test.
const FIRST_NATIVE_RESOURCE: u32 = 3;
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
        let mut transport = Transport::open(device)?;
        let optional = if cfg!(feature = "virtio-gpu-virgl") {
            F_VIRGL
        } else {
            0
        };
        let accepted = transport
            .negotiate_features(optional)
            .inspect_err(|_| transport.mark_failed())?;
        let ring = transport
            .alloc_dma(
                RESPONSE as usize + MAX_RESPONSE as usize,
                DmaConstraints::BELOW_4G,
            )
            .map_err(|_| "could not allocate VirtIO GPU queue")?;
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

    fn create_2d(
        &mut self,
        resource: u32,
        width: u32,
        height: u32,
        backing: &DmaBuffer,
    ) -> Result<(), &'static str> {
        self.command(
            RESOURCE_CREATE_2D,
            &[resource, B8G8R8X8_UNORM, width, height],
        )?;
        self.attach_backing(resource, backing)
    }

    fn set_scanout(
        &mut self,
        head: u32,
        resource: u32,
        width: u32,
        height: u32,
    ) -> Result<(), &'static str> {
        self.command(SET_SCANOUT, &[0, 0, width, height, head, resource])
    }

    fn transfer(
        &mut self,
        resource: u32,
        rect: Rect,
        start: u64,
        backing: &DmaBuffer,
    ) -> Result<(), &'static str> {
        backing.sync_for_device();
        self.command(
            TRANSFER_TO_HOST_2D,
            &[
                rect.x as u32,
                rect.y as u32,
                rect.width as u32,
                rect.height as u32,
                start as u32,
                (start >> 32) as u32,
                resource,
                0,
            ],
        )?;
        backing.sync_for_cpu();
        Ok(())
    }

    fn flush(&mut self, resource: u32, rect: Rect) -> Result<(), &'static str> {
        self.command(
            RESOURCE_FLUSH,
            &[
                rect.x as u32,
                rect.y as u32,
                rect.width as u32,
                rect.height as u32,
                resource,
                0,
            ],
        )
    }

    fn destroy_2d(&mut self, resource: u32) -> Result<(), &'static str> {
        self.command(RESOURCE_DETACH_BACKING, &[resource, 0])?;
        self.command(RESOURCE_UNREF, &[resource, 0])
    }

    fn scanouts(&mut self, count: u32) -> Result<fb::HostOutputs, &'static str> {
        if !(1..=MAX_SCANOUTS).contains(&count) {
            return Err("invalid VirtIO GPU scanout count");
        }
        let display = self.request(GET_DISPLAY_INFO, 0, &[], OK_DISPLAY_INFO)?;
        let mut modes: fb::HostOutputs = Default::default();
        for (head, entry) in display
            .as_chunks::<24>()
            .0
            .iter()
            .take(count as usize)
            .enumerate()
        {
            let word = |offset| u32::from_le_bytes(entry[offset..offset + 4].try_into().unwrap());
            let width = word(8) as usize;
            let height = word(12) as usize;
            if word(16) == 0 || width == 0 || height == 0 {
                continue;
            }
            if width
                .checked_mul(height)
                .is_none_or(|pixels| pixels > MAX_PIXELS)
            {
                return Err("VirtIO GPU scanout is too large");
            }
            modes[head] = Some((width as u32, height as u32));
        }
        Ok(modes)
    }
}

struct LegacyScanout {
    head: u32,
    id: u32,
    // Staging stays pinned for the boot, independently of DMA reset and fd close.
    staging: DmaBuffer,
    backing: Option<DmaBuffer>,
    mode: Mode,
}

impl LegacyScanout {
    fn new(
        transport: Transport,
        head: u32,
        width: usize,
        height: usize,
    ) -> Result<Self, &'static str> {
        let size = width * height * 4;
        let staging = DmaBuffer::new_scatter(size, DmaConstraints::BELOW_4G)
            .map_err(|_| "could not allocate VirtIO GPU staging pixels")?;
        let backing = transport
            .alloc_dma_scatter(size, DmaConstraints::BELOW_4G)
            .map_err(|_| "could not allocate VirtIO GPU resource backing")?;
        let mode = Mode {
            physical: staging.physical_address().0,
            mapped: staging.as_ptr() as u64,
            width,
            height,
            stride: width * 4,
            order: PixelOrder::Bgrx,
            write_combining: false,
        };
        let id = if head == 0 { 1 } else { head + 2 };
        Ok(Self {
            head,
            id,
            staging,
            backing: Some(backing),
            mode,
        })
    }

    fn rect(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: self.mode.width,
            height: self.mode.height,
        }
    }

    fn restore(&self, queue: &mut ControlQueue) -> Result<(), &'static str> {
        queue.set_scanout(
            self.head,
            self.id,
            self.mode.width as u32,
            self.mode.height as u32,
        )?;
        queue.flush(self.id, self.rect())
    }

    fn submit(&mut self, queue: &mut ControlQueue, rect: Rect) -> Result<(), &'static str> {
        let backing = self.backing.as_mut().unwrap();
        let start = rect.y * self.mode.stride + rect.x * 4;
        let row_bytes = rect.width * 4;
        for row in 0..rect.height {
            let offset = start + row * self.mode.stride;
            // The legacy staging mapping is shared with userspace.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    self.staging.as_ptr().add(offset),
                    backing.as_ptr().add(offset),
                    row_bytes,
                );
            }
        }
        queue.transfer(self.id, rect, start as u64, backing)?;
        queue.flush(self.id, rect)
    }
}

struct ScanoutResource {
    head: u32,
    handle: u32,
    id: u32,
    width: u32,
    height: u32,
    backing: DmaBuffer,
}

struct Gpu {
    control: Option<ControlQueue>,
    legacy: Vec<LegacyScanout>,
    native: Vec<ScanoutResource>,
    disabled: u32,
    active_resources: [u32; MAX_SCANOUTS as usize],
    host: fb::HostOutputs,
    scanout_count: u32,
    events_read: u64,
    events_clear: u64,
    #[cfg(feature = "virtio-gpu-virgl")]
    virgl_available: bool,
    #[cfg(feature = "user-test")]
    truncate_on_head: Option<u32>,
    #[cfg(feature = "user-test")]
    fail_batch_reserve: bool,
    #[cfg(feature = "user-test")]
    delay_async: bool,
}

impl Gpu {
    fn initialize(device: &PciDevice) -> Result<Self, &'static str> {
        // The queue is live. Make Gpu::drop responsible for stopping it
        // before issuing any further fallible configuration or control requests.
        let mut gpu = Self {
            control: Some(ControlQueue::start(device)?),
            host: Default::default(),
            scanout_count: 0,
            events_read: 0,
            events_clear: 0,
            legacy: Vec::new(),
            native: Vec::new(),
            disabled: 0,
            active_resources: [0; MAX_SCANOUTS as usize],
            #[cfg(feature = "virtio-gpu-virgl")]
            virgl_available: false,
            #[cfg(feature = "user-test")]
            truncate_on_head: None,
            #[cfg(feature = "user-test")]
            fail_batch_reserve: false,
            #[cfg(feature = "user-test")]
            delay_async: false,
        };
        let queue = gpu.control.as_mut().unwrap();
        let transport = queue.transport;
        gpu.events_read = transport.config_u32_address(device, 0)?;
        gpu.events_clear = transport.config_u32_address(device, 4)?;
        gpu.scanout_count = transport.read_config_u32(device, NUM_SCANOUTS)?;
        gpu.host = queue.scanouts(gpu.scanout_count)?;
        for head in 0..gpu.scanout_count {
            let (width, height) = gpu.host[head as usize].unwrap_or((1024, 768));
            gpu.legacy.push(LegacyScanout::new(
                transport,
                head,
                width as usize,
                height as usize,
            )?);
        }
        for output in &mut gpu.legacy {
            queue.create_2d(
                output.id,
                output.mode.width as u32,
                output.mode.height as u32,
                output.backing.as_ref().unwrap(),
            )?;
            if gpu.host[output.head as usize].is_some() {
                output.restore(queue)?;
                gpu.active_resources[output.head as usize] = output.id;
                output.submit(queue, output.rect())?;
            }
        }
        #[cfg(feature = "virtio-gpu-virgl")]
        {
            gpu.virgl_available = queue.virgl && virgl::discover(queue, device)?;
        }
        Ok(gpu)
    }

    fn reserve_batch(&mut self, updates: &[ScanoutUpdate<'_>]) -> FsResult<()> {
        let missing = |resources: &[ScanoutResource], update: &ScanoutUpdate<'_>| {
            resources
                .iter()
                .all(|resource| (resource.head, resource.handle) != (update.head, update.handle))
        };
        let count = updates
            .iter()
            .filter(|update| missing(&self.native, update))
            .count();
        self.native.try_reserve(count).map_err(|_| Errno::ENOMEM)?;
        let mut resources: Vec<ScanoutResource> = Vec::new();
        resources
            .try_reserve_exact(count)
            .map_err(|_| Errno::ENOMEM)?;
        for update in updates
            .iter()
            .filter(|update| missing(&self.native, update))
        {
            #[cfg(feature = "user-test")]
            if update.head == 1 && core::mem::take(&mut self.fail_batch_reserve) {
                return Err(Errno::ENOMEM);
            }
            let id = (FIRST_NATIVE_RESOURCE..)
                .find(|id| {
                    self.legacy.iter().all(|output| output.id != *id)
                        && self
                            .native
                            .iter()
                            .chain(&resources)
                            .all(|resource| resource.id != *id)
                })
                .unwrap();
            let backing = self
                .control
                .as_ref()
                .ok_or(Errno::EIO)?
                .transport
                .alloc_dma_scatter(update.mode.size(), DmaConstraints::BELOW_4G)
                .map_err(|_| Errno::ENOMEM)?;
            resources.push(ScanoutResource {
                head: update.head,
                handle: update.handle,
                id,
                width: update.mode.width,
                height: update.mode.height,
                backing,
            });
        }
        // Every backing is owned by the adapter before a device command can
        // see it. A failed reservation drops just its local allocations.
        self.native.extend(resources);
        Ok(())
    }

    fn submit_batch(
        &mut self,
        updates: &[ScanoutUpdate<'_>],
        first_new: usize,
    ) -> Result<(), &'static str> {
        let queue = self.control.as_mut().unwrap();
        for resource in &self.native[first_new..] {
            queue.create_2d(
                resource.id,
                resource.width,
                resource.height,
                &resource.backing,
            )?;
        }
        let mut targets = [(0, 0, 0, 0, full_rect(0, 0)); MAX_SCANOUTS as usize];
        for (update, target) in updates.iter().zip(&mut targets) {
            let index = self
                .native
                .iter()
                .position(|resource| {
                    (resource.head, resource.handle) == (update.head, update.handle)
                })
                .unwrap();
            let resource = &mut self.native[index];
            let rect = update
                .damage
                .filter(|_| index < first_new)
                .unwrap_or_else(|| full_rect(resource.width, resource.height));
            let stride = update.mode.stride as usize;
            update.pixels.copy_rect(&mut resource.backing, stride, rect);
            let offset = (rect.y * stride + rect.x * 4) as u64;
            queue.transfer(resource.id, rect, offset, &resource.backing)?;
            *target = (
                update.head,
                resource.id,
                resource.width,
                resource.height,
                rect,
            );
        }
        for &(head, id, width, height, damage) in &targets[..updates.len()] {
            #[cfg(feature = "user-test")]
            if self.truncate_on_head == Some(head) {
                self.truncate_on_head = None;
                queue.truncate_next = true;
            }
            let active = &mut self.active_resources[head as usize];
            let flush = if *active == id {
                damage
            } else {
                queue.set_scanout(head, id, width, height)?;
                *active = id;
                full_rect(width, height)
            };
            queue.flush(id, flush)?;
            self.disabled &= !(1 << head);
        }
        Ok(())
    }

    fn restore_legacy(&mut self, head: u32) -> Result<(), &'static str> {
        let queue = self.control.as_mut().unwrap();
        if self.disabled & (1 << head) == 0
            && self.native.iter().all(|resource| resource.head != head)
        {
            return Ok(());
        }
        if self.host[head as usize].is_some() {
            let legacy = self
                .legacy
                .iter()
                .find(|output| output.head == head)
                .unwrap();
            legacy.restore(queue)?;
            self.active_resources[head as usize] = legacy.id;
        } else {
            self.active_resources[head as usize] = 0;
        }
        self.disabled &= !(1 << head);
        while let Some(index) = self
            .native
            .iter()
            .position(|resource| resource.head == head)
        {
            queue.destroy_2d(self.native[index].id)?;
            self.native.swap_remove(index);
        }
        Ok(())
    }

    fn finish_runtime(&mut self, result: Result<(), &'static str>) -> FsResult<()> {
        result.map_err(|error| {
            self.stop_adapter();
            crate::kwarn!("{error}");
            Errno::EIO
        })
    }

    fn stop_adapter(&mut self) -> bool {
        let Some(control) = self.control.take() else {
            return true;
        };
        let stopped = control.transport.stop();
        if !stopped {
            core::mem::forget(control.ring);
            core::mem::forget(core::mem::take(&mut self.native));
        } else {
            self.native.clear();
        }
        for output in &mut self.legacy {
            let backing = output.backing.take();
            if !stopped {
                core::mem::forget(backing);
            }
        }
        stopped
    }
}

fn full_rect(width: u32, height: u32) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: width as usize,
        height: height as usize,
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.stop_adapter();
    }
}

impl GpuDriver for Gpu {
    #[cfg(feature = "virtio-gpu-virgl")]
    fn render_driver(&self) -> Option<&'static str> {
        (self.virgl_available && !self.failed()).then_some("VirGL")
    }

    fn failed(&self) -> bool {
        self.control.is_none()
    }

    fn enabled_heads(&self) -> u32 {
        if self.failed() {
            return 0;
        }
        self.active_resources
            .iter()
            .enumerate()
            .fold(0, |mask, (head, resource)| {
                mask | (u32::from(*resource != 0) << head)
            })
    }

    #[cfg(feature = "user-test")]
    fn delay_async(&mut self) {
        if core::mem::take(&mut self.delay_async) {
            crate::scheduler::sleep_ms(250);
        }
    }

    fn topology(&mut self) -> FsResult<Option<fb::HostOutputs>> {
        if self.failed() || read::<u32>(self.events_read, 0) & 1 == 0 {
            return Ok(None);
        }
        write(self.events_clear, 0, 1u32);
        let queue = self.control.as_mut().unwrap();
        let changed = queue.scanouts(self.scanout_count).and_then(|host| {
            for (head, size) in host.iter().enumerate() {
                if size.is_none() && self.active_resources[head] != 0 {
                    queue.set_scanout(head as u32, 0, 0, 0)?;
                    self.active_resources[head] = 0;
                }
            }
            self.host = host;
            Ok(host)
        });
        match changed {
            Ok(host) => Ok(Some(host)),
            Err(error) => self.finish_runtime(Err(error)).map(|()| None),
        }
    }

    fn apply(&mut self, updates: &[ScanoutUpdate<'_>], disabled: &[u32]) -> FsResult<()> {
        if self.failed() {
            return Err(Errno::EIO);
        }
        let first_new = self.native.len();
        self.reserve_batch(updates)?;
        let result = self.submit_batch(updates, first_new).and_then(|()| {
            for &head in disabled {
                self.control.as_mut().unwrap().set_scanout(head, 0, 0, 0)?;
                self.disabled |= 1 << head;
                self.active_resources[head as usize] = 0;
            }
            Ok(())
        });
        self.finish_runtime(result)
    }

    fn destroy_scanout(&mut self, head: u32, handle: u32) -> FsResult<()> {
        let queue = self.control.as_mut().ok_or(Errno::EIO)?;
        if let Some(index) = self
            .native
            .iter()
            .position(|resource| (resource.head, resource.handle) == (head, handle))
        {
            let result = queue.destroy_2d(self.native[index].id);
            self.finish_runtime(result)?;
            self.native.swap_remove(index);
        }
        Ok(())
    }

    fn release_scanout(&mut self, head: u32) -> FsResult<()> {
        if self.failed() {
            return Err(Errno::EIO);
        }
        let result = self.restore_legacy(head);
        self.finish_runtime(result)
    }

    fn present(&mut self, head: u32, rect: Rect) -> FsResult<()> {
        let queue = self.control.as_mut().ok_or(Errno::EIO)?;
        let output = self
            .legacy
            .iter_mut()
            .find(|output| output.head == head)
            .ok_or(Errno::EINVAL)?;
        let result = output.submit(queue, rect).and_then(|()| {
            let index = head as usize;
            if self.host[index].is_some() && self.active_resources[index] != output.id {
                output.restore(queue)?;
                self.active_resources[index] = output.id;
            }
            Ok(())
        });
        self.finish_runtime(result)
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
        if params
            .get("saeos.test.gpu-fail")
            .and_then(fb::parse_address)
            == Some(device.address)
        {
            gpu.truncate_on_head = Some(1);
        }
        gpu.delay_async = params
            .get("saeos.test.gpu-delay")
            .and_then(fb::parse_address)
            == Some(device.address);
        gpu.fail_batch_reserve = params
            .get("saeos.test.gpu-reserve-fail")
            .and_then(fb::parse_address)
            == Some(device.address);
        gpu
    };
    let modes: Vec<_> = gpu
        .legacy
        .iter()
        .map(|output| {
            let frames = output.staging.scattered_frames().map(|frames| {
                let addrs: Vec<u64> = frames.iter().map(|f| f.0).collect();
                alloc::sync::Arc::<[u64]>::from(addrs)
            });
            (output.head, output.mode, frames)
        })
        .collect();
    let host = gpu.host;
    fb::register_gpu(
        device.address,
        "VirtIO GPU",
        &modes,
        &[(1024, 768), (1280, 720)],
        Box::new(gpu),
        host,
    )
    .then_some(())
    .ok_or("duplicate VirtIO GPU display")
}
