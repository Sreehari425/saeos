//! Native modesetting sessions and userspace scanout buffers.

use super::{DisplayState, Mode, PixelOrder, Registered, registered};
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

#[derive(Clone, Copy)]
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
    modeset: bool,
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

    fn mode(&self, id: u32) -> FsResult<ScanoutMode> {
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
    fn new(size: usize, pinned_bytes: &Arc<AtomicUsize>) -> FsResult<Arc<Self>> {
        let charge = size.max(PAGE_SIZE as usize).next_power_of_two();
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
        let memory =
            DmaBuffer::new(size, DmaConstraints::below(1 << 47)).map_err(|_| Errno::ENOMEM)?;
        Ok(Arc::new(Self {
            memory,
            _charge: charge,
        }))
    }

    pub(crate) fn copy_into(&self, target: &mut DmaBuffer) {
        assert_eq!(self.memory.len(), target.len());
        // The source is shared with userspace. Keep the copy on raw pointers.
        unsafe {
            core::ptr::copy_nonoverlapping(self.memory.as_ptr(), target.as_ptr(), target.len());
        }
    }
}

struct Buffer {
    handle: u32,
    mode: u32,
    pixels: Arc<ScanoutPixels>,
}

pub(super) struct Owner {
    session: u64,
    buffers: Vec<Buffer>,
    active: Option<u32>,
    event: Option<[u8; abi::EVENT_SIZE]>,
}

impl Owner {
    fn buffer(&self, handle: u32) -> FsResult<&Buffer> {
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
}

struct DisplayFile {
    stat: Stat,
    index: usize,
    session: u64,
    next_buffer: AtomicU64,
    released: AtomicBool,
    output: Arc<Registered>,
}

pub(crate) fn open(index: usize, stat: Stat) -> FsResult<Arc<dyn Inode>> {
    Ok(Arc::new(DisplayFile {
        stat,
        index,
        session: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
        next_buffer: AtomicU64::new(1),
        released: AtomicBool::new(false),
        output: registered(index)?,
    }))
}

impl DisplayFile {
    fn owner<'a>(&self, owner: &'a mut Option<Owner>) -> FsResult<&'a mut Owner> {
        owner
            .as_mut()
            .filter(|owner| owner.session == self.session)
            .ok_or(Errno::EACCES)
    }

    fn release(&self) -> FsResult<()> {
        if !self.output.native.modeset {
            return Err(Errno::EOPNOTSUPP);
        }
        let result = {
            let mut state = self.output.state.lock();
            self.owner(&mut state.owner)?;
            let result = state.display.release_scanout();
            state.owner = None;
            self.released.store(true, Ordering::Relaxed);
            result
        };
        crate::scheduler::wake_io();
        result
    }

    fn query_output(&self, state: &DisplayState, record: &mut [u8]) {
        let mut capabilities = 0;
        if self.output.native.modeset {
            capabilities |= abi::CAP_MODESET;
        }
        if self.output.shares_console {
            capabilities |= abi::CAP_CONSOLE;
        }
        if state.display.render_driver().is_some() {
            capabilities |= abi::CAP_VIRGL;
        }
        if state.display.failed() {
            capabilities |= abi::CAP_FAILED;
        }
        let pci = self.output.address.map_or(abi::PCI_ABSENT, |address| {
            u32::from_be_bytes([0, address.bus, address.device, address.function])
        });
        let name = self.output.name.as_bytes();
        let name_len = name.len().min(32);
        abi::set_words(
            record,
            &[
                abi::ABI_VERSION,
                self.index as u32,
                capabilities,
                pci,
                self.output.native.modes.len() as u32,
                state.owner.as_ref().map_or(0, Owner::current_mode),
                name_len as u32,
                0,
            ],
        );
        record[32..32 + name_len].copy_from_slice(&name[..name_len]);
    }

    fn allocate(&self, owner: &mut Owner, mode_id: u32) -> FsResult<u64> {
        let mode = self.output.native.mode(mode_id)?;
        if owner.buffers.len() == MAX_BUFFERS {
            return Err(Errno::ENOSPC);
        }
        owner.buffers.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        let handle =
            u32::try_from(self.next_buffer.load(Ordering::Relaxed)).map_err(|_| Errno::ENOSPC)?;
        let pixels = ScanoutPixels::new(mode.size(), &self.output.native.pinned_bytes)?;
        self.next_buffer.fetch_add(1, Ordering::Relaxed);
        owner.buffers.push(Buffer {
            handle,
            mode: mode_id,
            pixels,
        });
        Ok(u64::from(handle))
    }

    fn execute(&self, state: &mut DisplayState, request: u64, record: &mut [u8]) -> FsResult<u64> {
        let native = &self.output.native;
        match request {
            abi::GET_OUTPUT => {
                self.query_output(state, record);
                return Ok(0);
            }
            abi::GET_MODE => {
                let id = abi::word(record, 0);
                let mode = native.mode(id)?;
                abi::set_words(
                    record,
                    &[id, mode.width, mode.height, mode.stride, mode.format],
                );
                return Ok(0);
            }
            _ => {}
        }
        if state.display.failed() {
            return Err(Errno::EIO);
        }
        if !native.modeset {
            return Err(Errno::EOPNOTSUPP);
        }
        if request == abi::ACQUIRE {
            if state.users != 0 || state.owner.is_some() {
                return Err(Errno::EBUSY);
            }
            self.released.store(false, Ordering::Relaxed);
            state.owner = Some(Owner {
                session: self.session,
                buffers: Vec::new(),
                active: None,
                event: None,
            });
            return Ok(0);
        }

        let owner = self.owner(&mut state.owner)?;
        match request {
            abi::ALLOCATE => return self.allocate(owner, abi::word(record, 0)),
            abi::GET_BUFFER => {
                let buffer = owner.buffer(abi::word(record, 0))?;
                let mode = native.mode(buffer.mode)?;
                abi::set_words(
                    record,
                    &[
                        buffer.handle,
                        buffer.mode,
                        mode.width,
                        mode.height,
                        mode.stride,
                        mode.format,
                    ],
                );
                abi::set_wide(record, 24, mode.size() as u64);
                abi::set_wide(record, 32, u64::from(buffer.handle) * PAGE_SIZE);
            }
            abi::DESTROY => {
                let handle = abi::word(record, 0);
                if owner.active == Some(handle) {
                    return Err(Errno::EBUSY);
                }
                let index = owner
                    .buffers
                    .iter()
                    .position(|buffer| buffer.handle == handle)
                    .ok_or(Errno::ENOENT)?;
                state.display.destroy_scanout(handle)?;
                owner.buffers.swap_remove(index);
            }
            abi::COMMIT => {
                let mode_id = abi::word(record, 0);
                let handle = abi::word(record, 1);
                let flags = abi::word(record, 2);
                let mode = native.mode(mode_id)?;
                let buffer = owner.buffer(handle)?;
                if buffer.mode != mode_id
                    || abi::word(record, 3) != 0
                    || flags & !abi::COMMIT_TEST_ONLY != 0
                {
                    return Err(Errno::EINVAL);
                }
                if flags == abi::COMMIT_TEST_ONLY {
                    return Ok(0);
                }
                if owner.event.is_some() {
                    return Err(Errno::EAGAIN);
                }
                state.display.commit_scanout(handle, mode, &buffer.pixels)?;
                let retired = owner.active.replace(handle).filter(|&old| old != handle);
                let mut event = [0; abi::EVENT_SIZE];
                abi::set_wide(&mut event, 0, abi::wide(record, 16));
                abi::set_words(&mut event[8..], &[handle, retired.unwrap_or(0)]);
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
        let result = self.execute(&mut self.output.state.lock(), request, record);
        if result == Err(Errno::EIO) || (request == abi::COMMIT && result.is_ok()) {
            crate::scheduler::wake_io();
        }
        result
    }

    fn mmap(&self, offset: u64, length: u64) -> FsResult<DeviceMapping> {
        let mut state = self.output.state.lock();
        if state.display.failed() {
            return Err(Errno::EIO);
        }
        if !offset.is_multiple_of(PAGE_SIZE) {
            return Err(Errno::EINVAL);
        }
        let handle = u32::try_from(offset / PAGE_SIZE).map_err(|_| Errno::EINVAL)?;
        let buffer = self.owner(&mut state.owner)?.buffer(handle)?;
        let mapped = (buffer.pixels.memory.len() as u64).next_multiple_of(PAGE_SIZE);
        if length == 0 || length > mapped {
            return Err(Errno::EINVAL);
        }
        Ok(DeviceMapping {
            physical: buffer.pixels.memory.device_address().0,
            write_combining: false,
            owner: Some(buffer.pixels.clone()),
        })
    }

    fn poll_events(&self) -> i16 {
        let mut state = self.output.state.lock();
        let failed = state.display.failed();
        let ready = self
            .owner(&mut state.owner)
            .is_ok_and(|owner| owner.event.is_some());
        let mut events = if ready { POLLIN } else { 0 };
        if failed {
            events |= POLLERR;
        } else if self.released.load(Ordering::Relaxed) {
            events |= POLLHUP;
        }
        events
    }

    fn read_stream(&self, record: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        if record.is_empty() {
            return Ok(0);
        }
        if record.len() < abi::EVENT_SIZE {
            return Err(Errno::EINVAL);
        }
        crate::scheduler::wait_io(|| {
            let mut state = self.output.state.lock();
            let failed = state.display.failed();
            if let Ok(owner) = self.owner(&mut state.owner) {
                if let Some(event) = owner.event.take() {
                    record[..abi::EVENT_SIZE].copy_from_slice(&event);
                    return ControlFlow::Break(Ok(abi::EVENT_SIZE));
                }
            } else if !failed {
                return ControlFlow::Break(Err(Errno::EACCES));
            }
            if failed {
                ControlFlow::Break(Err(Errno::EIO))
            } else if nonblocking {
                ControlFlow::Break(Err(Errno::EAGAIN))
            } else if crate::scheduler::signal_pending() {
                ControlFlow::Break(Err(Errno::EINTR))
            } else {
                ControlFlow::Continue(None)
            }
        })
    }
}

impl Drop for DisplayFile {
    fn drop(&mut self) {
        let _ = self.release();
    }
}
