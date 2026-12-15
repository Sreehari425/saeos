//! Native modesetting sessions and userspace scanout buffers.

use super::{
    Backend, ControllerState, DisplayState, Mode, PixelOrder, Registered, ScanoutUpdate, registered,
};
use crate::fs::inode::DeviceMapping;
use crate::fs::readiness::{POLLERR, POLLHUP, POLLIN};
use crate::fs::{Errno, FsResult, Inode, Stat};
use crate::mm::dma::{DmaBuffer, DmaConstraints};
use crate::mm::vma::PAGE_SIZE;
use crate::syscall::abi::display as abi;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::ops::ControlFlow;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const MAX_BUFFERS: usize = 16;
const PIXEL_BUDGET: usize = 128 * 1024 * 1024;
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScanoutMode {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    format: u32,
}

impl ScanoutMode {
    pub fn size(self) -> usize {
        self.stride as usize * self.height as usize
    }
}

pub(super) struct Output {
    modes: Vec<ScanoutMode>,
    pub(super) modeset: bool,
    pinned_bytes: Arc<AtomicUsize>,
}

impl Output {
    pub(super) fn new(boot: Mode, extra: &[(u32, u32)]) -> Self {
        let format = match boot.order {
            PixelOrder::Bgrx => abi::FORMAT_BGRX8888,
            PixelOrder::Rgbx => abi::FORMAT_RGBX8888,
        };
        let mut modes = alloc::vec![ScanoutMode {
            width: boot.width as u32,
            height: boot.height as u32,
            stride: boot.stride as u32,
            format,
        }];
        for &(width, height) in extra {
            if !modes
                .iter()
                .any(|mode| (mode.width, mode.height) == (width, height))
            {
                modes.push(ScanoutMode {
                    width,
                    height,
                    stride: width * 4,
                    format,
                });
            }
        }
        Self {
            modes,
            modeset: !extra.is_empty(),
            pinned_bytes: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(super) fn host_mode(&self, (width, height): (u32, u32)) -> ScanoutMode {
        ScanoutMode {
            width,
            height,
            stride: width * 4,
            format: self.modes[0].format,
        }
    }

    pub(super) fn mode(&self, id: u32) -> FsResult<ScanoutMode> {
        self.modes.get(id as usize).copied().ok_or(Errno::EINVAL)
    }
}

/// CPU-only pixels. The per-output charge lives as long as the last mapping.
pub(crate) struct ScanoutPixels {
    memory: DmaBuffer,
    // Field order returns the charge after freeing the memory.
    _charge: PixelCharge,
}

struct PixelCharge {
    bytes: usize,
    total: Arc<AtomicUsize>,
}

impl Drop for PixelCharge {
    fn drop(&mut self) {
        self.total.fetch_sub(self.bytes, Ordering::Release);
    }
}

impl ScanoutPixels {
    pub(super) fn source(&self) -> *const u8 {
        self.memory.as_ptr()
    }
    fn new(size: usize, pinned_bytes: &Arc<AtomicUsize>) -> FsResult<Arc<Self>> {
        let charge = size
            .max(PAGE_SIZE as usize)
            .next_multiple_of(PAGE_SIZE as usize);
        pinned_bytes
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |used| {
                used.checked_add(charge)
                    .filter(|&total| total <= PIXEL_BUDGET)
            })
            .map_err(|_| Errno::ENOSPC)?;
        let charge = PixelCharge {
            bytes: charge,
            total: pinned_bytes.clone(),
        };
        let memory = DmaBuffer::new_scatter(size, DmaConstraints::below(1 << 47))
            .map_err(|_| Errno::ENOMEM)?;
        Ok(Arc::new(Self {
            memory,
            _charge: charge,
        }))
    }

    #[cfg(feature = "virtio-gpu")]
    pub(crate) fn copy_rect(&self, target: &mut DmaBuffer, stride: usize, rect: super::Rect) {
        assert_eq!(self.memory.len(), target.len());
        if rect.x == 0 && rect.width * 4 == stride {
            let offset = rect.y * stride;
            unsafe {
                core::ptr::copy_nonoverlapping(
                    self.memory.as_ptr().add(offset),
                    target.as_ptr().add(offset),
                    stride * rect.height,
                );
            }
            return;
        }
        // Userspace owns the source mapping. Copy only the requested rows.
        for y in rect.y..rect.y + rect.height {
            let offset = y * stride + rect.x * 4;
            unsafe {
                core::ptr::copy_nonoverlapping(
                    self.memory.as_ptr().add(offset),
                    target.as_ptr().add(offset),
                    rect.width * 4,
                );
            }
        }
    }
}

pub(super) struct Buffer {
    pub handle: u32,
    pub mode: u32,
    geometry: ScanoutMode,
    pub pixels: Arc<ScanoutPixels>,
}

impl Buffer {
    pub(super) fn encode(&self, record: &mut [u8]) {
        let mode = self.geometry;
        abi::set_words(
            record,
            &[
                self.handle,
                self.mode,
                mode.width,
                mode.height,
                mode.stride,
                mode.format,
            ],
        );
        abi::set_wide(record, 24, mode.size() as u64);
        abi::set_wide(record, 32, u64::from(self.handle) * PAGE_SIZE);
    }

    pub(super) fn mapping(&self, length: u64) -> FsResult<DeviceMapping> {
        let mapped = (self.pixels.memory.len() as u64).next_multiple_of(PAGE_SIZE);
        if length == 0 || length > mapped {
            return Err(Errno::EINVAL);
        }
        let page_count = usize::try_from(length.div_ceil(PAGE_SIZE)).map_err(|_| Errno::EINVAL)?;
        let frames = self
            .pixels
            .memory
            .scattered_frames()
            .map(|frames| frames.iter().take(page_count).map(|f| f.0).collect());
        Ok(DeviceMapping {
            physical: self.pixels.memory.physical_address().0,
            frames,
            write_combining: false,
            uncacheable: false,
            dontfork: false,
            owner: Some(self.pixels.clone()),
        })
    }
}

pub(super) fn mapping_handle(offset: u64) -> FsResult<u32> {
    if !offset.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    u32::try_from(offset / PAGE_SIZE).map_err(|_| Errno::EINVAL)
}

pub(super) struct Owner {
    pub(super) session: u64,
    pub(super) seat: u64,
    buffers: Vec<Buffer>,
    active: Option<u32>,
    event: Option<[u8; abi::EVENT_SIZE]>,
}

impl Owner {
    pub(super) fn clear_event(&mut self) {
        self.event = None;
    }

    pub(super) fn buffer(&self, handle: u32) -> FsResult<&Buffer> {
        self.buffers
            .iter()
            .find(|buffer| buffer.handle == handle)
            .ok_or(Errno::ENOENT)
    }

    fn current_mode(&self) -> u32 {
        self.active
            .and_then(|handle| self.buffer(handle).ok())
            .map_or(0, |buffer| buffer.mode)
    }

    pub(super) fn prepare(
        &self,
        mode: u32,
        geometry: ScanoutMode,
        handle: u32,
    ) -> FsResult<(ScanoutMode, &Arc<ScanoutPixels>)> {
        let buffer = self.buffer(handle)?;
        if buffer.mode != mode || buffer.geometry != geometry {
            return Err(Errno::EINVAL);
        }
        Ok((geometry, &buffer.pixels))
    }

    pub(super) fn activate(&mut self, handle: u32) -> u32 {
        let old = core::mem::replace(&mut self.active, (handle != 0).then_some(handle));
        old.filter(|&old| old != handle).unwrap_or(0)
    }

    pub(super) fn destroy(
        &mut self,
        backend: &mut Backend,
        head: u32,
        handle: u32,
    ) -> FsResult<()> {
        if self.active == Some(handle) {
            return Err(Errno::EBUSY);
        }
        let index = self
            .buffers
            .iter()
            .position(|buffer| buffer.handle == handle)
            .ok_or(Errno::ENOENT)?;
        backend.gpu()?.destroy_scanout(head, handle)?;
        self.buffers.swap_remove(index);
        Ok(())
    }
}

pub(super) struct Session {
    pub(super) id: u64,
    pub(super) seat: u64,
    next_buffer: AtomicU64,
    released: AtomicBool,
}

impl Session {
    pub(super) fn new() -> Self {
        Self::for_seat(0)
    }

    pub(super) fn for_seat(seat: u64) -> Self {
        Self {
            seat,
            id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            next_buffer: AtomicU64::new(1),
            released: AtomicBool::new(false),
        }
    }

    pub(super) fn owner<'a>(&self, state: &'a DisplayState) -> FsResult<&'a Owner> {
        state
            .owner
            .as_ref()
            .filter(|owner| owner.session == self.id)
            .ok_or(Errno::EACCES)
    }

    pub(super) fn owner_mut<'a>(&self, state: &'a mut DisplayState) -> FsResult<&'a mut Owner> {
        state
            .owner
            .as_mut()
            .filter(|owner| owner.session == self.id)
            .ok_or(Errno::EACCES)
    }

    pub(super) fn can_claim(&self, state: &DisplayState) -> bool {
        state.users == 0 && (state.owner.is_none() || self.owner(state).is_ok())
    }

    pub(super) fn claim(&self, state: &mut DisplayState) {
        self.released.store(false, Ordering::Relaxed);
        if state.shares_console && self.seat == 0 && state.owner.is_none() {
            crate::drivers::console::take_screen();
        }
        state.owner.get_or_insert_with(|| Owner {
            session: self.id,
            seat: self.seat,
            buffers: Vec::new(),
            active: None,
            event: None,
        });
    }

    pub(super) fn release_output(
        &self,
        backend: &mut Backend,
        state: &mut DisplayState,
        head: u32,
    ) -> FsResult<()> {
        self.owner(state)?;
        let result = backend.gpu()?.release_scanout(head);
        state.owner = None;
        if state.shares_console && self.seat == 0 {
            crate::drivers::console::release_screen_keep_vt();
            crate::fs::physical_tty::redraw_vt(crate::drivers::seat::active_vt());
        }
        self.finish_release();
        result
    }

    pub(super) fn allocate(
        &self,
        output: &Output,
        owner: &mut Owner,
        mode_id: u32,
        mode: ScanoutMode,
    ) -> FsResult<u64> {
        if owner.buffers.len() >= MAX_BUFFERS {
            return Err(Errno::ENOSPC);
        }
        owner.buffers.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        let handle =
            u32::try_from(self.next_buffer.load(Ordering::Relaxed)).map_err(|_| Errno::ENOSPC)?;
        let pixels = ScanoutPixels::new(mode.size(), &output.pinned_bytes)?;
        self.next_buffer.fetch_add(1, Ordering::Relaxed);
        owner.buffers.push(Buffer {
            handle,
            mode: mode_id,
            geometry: mode,
            pixels,
        });
        Ok(u64::from(handle))
    }

    pub(super) fn finish_release(&self) {
        self.released.store(true, Ordering::Relaxed);
    }

    pub(super) fn is_released(&self) -> bool {
        self.released.load(Ordering::Relaxed)
    }

    pub(super) fn poll_events(&self, ready: bool, failed: bool) -> i16 {
        let mut events = if ready { POLLIN } else { 0 };
        if failed {
            events |= POLLERR;
        } else if self.is_released() {
            events |= POLLHUP;
        }
        events
    }
}

pub(super) fn read_event<const N: usize>(
    record: &mut [u8],
    nonblocking: bool,
    mut take: impl FnMut() -> FsResult<Option<[u8; N]>>,
) -> FsResult<usize> {
    if record.is_empty() {
        return Ok(0);
    }
    if record.len() < N {
        return Err(Errno::EINVAL);
    }
    crate::scheduler::wait_io(|| match take() {
        Ok(Some(event)) => {
            record[..N].copy_from_slice(&event);
            ControlFlow::Break(Ok(N))
        }
        Err(error) => ControlFlow::Break(Err(error)),
        Ok(None) if nonblocking => ControlFlow::Break(Err(Errno::EAGAIN)),
        Ok(None) if crate::scheduler::signal_pending() => ControlFlow::Break(Err(Errno::EINTR)),
        Ok(None) => ControlFlow::Continue(None),
    })
}

pub(super) fn pci_word(address: Option<super::Address>) -> u32 {
    address.map_or(abi::PCI_ABSENT, |address| {
        u32::from_be_bytes([0, address.bus, address.device, address.function])
    })
}

pub(super) fn encode_info(record: &mut [u8], mut fields: [u32; 8], name: &str) {
    let name = name.as_bytes();
    let len = name.len().min(32);
    fields[6] = len as u32;
    abi::set_words(record, &fields);
    record[32..32 + len].copy_from_slice(&name[..len]);
}

pub(super) fn query_output(
    output: &Registered,
    index: usize,
    state: &ControllerState,
    record: &mut [u8],
) {
    let mut capabilities = 0;
    if output.native.modeset {
        capabilities |= abi::CAP_MODESET;
    }
    if output.shares_console {
        capabilities |= abi::CAP_CONSOLE;
    }
    if state.backend.render_driver().is_some() {
        capabilities |= abi::CAP_VIRGL;
    }
    if state.backend.failed() {
        capabilities |= abi::CAP_FAILED;
    }
    encode_info(
        record,
        [
            abi::ABI_VERSION,
            index as u32,
            capabilities,
            pci_word(output.address),
            output.native.modes.len() as u32,
            state.outputs[output.slot]
                .owner
                .as_ref()
                .map_or(0, Owner::current_mode),
            0,
            0,
        ],
        output.name,
    );
}

pub(super) fn query_mode(mode: ScanoutMode, record: &mut [u8]) {
    let id = abi::word(record, 0);
    abi::set_words(
        record,
        &[id, mode.width, mode.height, mode.stride, mode.format],
    );
}

struct DisplayFile {
    stat: Stat,
    index: usize,
    session: Session,
    output: Arc<Registered>,
}

pub(crate) fn open(index: usize, stat: Stat) -> FsResult<Arc<dyn Inode>> {
    Ok(Arc::new(DisplayFile {
        stat,
        index,
        session: Session::new(),
        output: registered(index)?,
    }))
}

impl DisplayFile {
    fn release(&self) -> FsResult<()> {
        if !self.output.native.modeset {
            return Err(Errno::EOPNOTSUPP);
        }
        let result = {
            let mut state = self.output.controller.idle();
            let ControllerState {
                backend, outputs, ..
            } = &mut *state;
            self.session
                .release_output(backend, &mut outputs[self.output.slot], self.output.head)
        };
        if result != Err(Errno::EACCES) {
            crate::scheduler::wake_io();
        }
        result
    }

    fn execute(
        &self,
        state: &mut ControllerState,
        request: u64,
        record: &mut [u8],
    ) -> FsResult<u64> {
        let native = &self.output.native;
        match request {
            abi::GET_OUTPUT => {
                query_output(&self.output, self.index, state, record);
                return Ok(0);
            }
            abi::GET_MODE => {
                query_mode(native.mode(abi::word(record, 0))?, record);
                return Ok(0);
            }
            _ => {}
        }
        if state.backend.failed() {
            return Err(Errno::EIO);
        }
        if !native.modeset {
            return Err(Errno::EOPNOTSUPP);
        }
        if !crate::drivers::seat::permits(0) {
            return Err(Errno::EACCES);
        }
        let display = &mut state.outputs[self.output.slot];
        if request == abi::ACQUIRE {
            if display.owner.is_some() || !self.session.can_claim(display) {
                return Err(Errno::EBUSY);
            }
            self.session.claim(display);
            return Ok(0);
        }

        let owner = self.session.owner_mut(display)?;
        match request {
            abi::ALLOCATE => {
                let id = abi::word(record, 0);
                return self.session.allocate(native, owner, id, native.mode(id)?);
            }
            abi::GET_BUFFER => owner.buffer(abi::word(record, 0))?.encode(record),
            abi::DESTROY => {
                owner.destroy(&mut state.backend, self.output.head, abi::word(record, 0))?
            }
            abi::COMMIT => {
                let handle = abi::word(record, 1);
                let flags = abi::word(record, 2);
                let id = abi::word(record, 0);
                let (mode, pixels) = owner.prepare(id, native.mode(id)?, handle)?;
                let update = ScanoutUpdate {
                    head: self.output.head,
                    handle,
                    mode,
                    pixels,
                    damage: None,
                };
                if abi::word(record, 3) != 0 || flags & !abi::COMMIT_TEST_ONLY != 0 {
                    return Err(Errno::EINVAL);
                }
                if flags == abi::COMMIT_TEST_ONLY {
                    return Ok(0);
                }
                if owner.event.is_some() {
                    return Err(Errno::EAGAIN);
                }
                state.backend.gpu()?.commit(&[update])?;
                let retired = owner.activate(handle);
                let mut event = [0; abi::EVENT_SIZE];
                abi::set_wide(&mut event, 0, abi::wide(record, 16));
                abi::set_words(&mut event[8..], &[handle, retired]);
                owner.event = Some(event);
            }
            _ => return Err(Errno::ENOTTY),
        }
        Ok(0)
    }
}

impl Inode for DisplayFile {
    fn stat(&self) -> Stat {
        self.stat
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn is_stream(&self) -> bool {
        true
    }
    fn supports_nonblocking(&self) -> bool {
        true
    }

    fn ioctl_record(&self, request: u64, record: &mut [u8]) -> FsResult<u64> {
        if request == abi::RELEASE {
            return self.release().map(|()| 0);
        }
        let result =
            if request == abi::DESTROY || (request == abi::COMMIT && abi::word(record, 2) == 0) {
                self.execute(&mut self.output.controller.idle(), request, record)
            } else {
                self.execute(&mut self.output.controller.state.lock(), request, record)
            };
        if result == Err(Errno::EIO)
            || (request == abi::COMMIT && result.is_ok() && abi::word(record, 2) == 0)
        {
            crate::scheduler::wake_io();
        }
        result
    }

    fn mmap(&self, offset: u64, length: u64) -> FsResult<DeviceMapping> {
        let state = self.output.controller.state.lock();
        if state.backend.failed() {
            return Err(Errno::EIO);
        }
        self.session
            .owner(&state.outputs[self.output.slot])?
            .buffer(mapping_handle(offset)?)?
            .mapping(length)
    }

    fn poll_events(&self) -> i16 {
        let state = self.output.controller.state.lock();
        let ready = self
            .session
            .owner(&state.outputs[self.output.slot])
            .is_ok_and(|owner| owner.event.is_some());
        self.session.poll_events(ready, state.backend.failed())
    }

    fn read_stream(&self, record: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        read_event(record, nonblocking, || {
            let mut state = self.output.controller.state.lock();
            let failed = state.backend.failed();
            let owner = self.session.owner_mut(&mut state.outputs[self.output.slot]);
            if let Ok(owner) = owner
                && let Some(event) = owner.event.take()
            {
                return Ok(Some(event));
            }
            if failed {
                return Err(Errno::EIO);
            }
            self.session.owner(&state.outputs[self.output.slot])?;
            Ok(None)
        })
    }
}

impl Drop for DisplayFile {
    fn drop(&mut self) {
        let _ = self.release();
    }
}
