//! GPU-scoped display sessions. They lease the same outputs as the per-output API.

use super::native::{ScanoutMode, ScanoutPixels};
use super::native::{
    Session, encode_info, mapping_handle, pci_word, query_mode, query_output, read_event,
};
use super::{Backend, Controller, ControllerState, DISPLAYS, Rect, Registered, ScanoutUpdate};
use crate::fs::inode::DeviceMapping;
use crate::fs::readiness::{POLLIN, POLLOUT, POLLPRI};
use crate::fs::{Errno, FsResult, Inode, Stat};
use crate::sync::SpinMutex;
use crate::syscall::abi::display as abi;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::ops::ControlFlow;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

struct GpuFile {
    stat: Stat,
    index: usize,
    controller: Arc<Controller>,
    // Ordered by head ID. Each pair contains the legacy display index.
    outputs: Vec<(usize, Arc<Registered>)>,
    session: Session,
    // Always accessed with the controller lock held.
    event: SpinMutex<Option<[u8; abi::GPU_EVENT_SIZE]>>,
    asynchronous: Arc<SpinMutex<AsyncResults>>,
    observed_generation: AtomicU64,
}

pub(crate) fn open(index: usize, stat: Stat) -> FsResult<Arc<dyn Inode>> {
    open_for_seat(index, stat, 0)
}

pub(super) fn open_for_seat(index: usize, stat: Stat, seat: u64) -> FsResult<Arc<dyn Inode>> {
    let registry = DISPLAYS.lock();
    let (_, controller) = registry.gpus.get(index).ok_or(Errno::ENODEV)?;
    let mut outputs: Vec<_> = registry
        .displays
        .iter()
        .enumerate()
        .filter(|(_, output)| Arc::ptr_eq(&output.controller, controller))
        .map(|(index, output)| (index, output.clone()))
        .collect();
    outputs.sort_unstable_by_key(|(_, output)| output.head);
    Ok(Arc::new(GpuFile {
        stat,
        index,
        controller: controller.clone(),
        outputs,
        session: Session::for_seat(seat),
        event: SpinMutex::new(None),
        asynchronous: Arc::new(SpinMutex::new(AsyncResults::default())),
        observed_generation: AtomicU64::new(0),
    }))
}

impl GpuFile {
    fn output(&self, head: u32) -> FsResult<&Registered> {
        self.outputs
            .iter()
            .find(|(_, output)| output.head == head)
            .map(|(_, output)| output.as_ref())
            .ok_or(Errno::EINVAL)
    }

    fn mode(state: &ControllerState, output: &Registered, id: u32) -> FsResult<ScanoutMode> {
        if id == abi::GPU_HOST_MODE {
            return state.host[output.head as usize]
                .map(|size| output.native.host_mode(size))
                .ok_or(Errno::ENODEV);
        }
        output.native.mode(id)
    }

    fn claimed_outputs<'a>(
        &'a self,
        state: &'a ControllerState,
    ) -> impl Iterator<Item = &'a Registered> {
        self.outputs
            .iter()
            .map(|(_, output)| output.as_ref())
            .filter(|output| self.session.owner(&state.outputs[output.slot]).is_ok())
    }

    fn buffer_output<'a>(
        &'a self,
        state: &'a ControllerState,
        handle: u32,
    ) -> FsResult<&'a Registered> {
        let mut claimed = self.claimed_outputs(state).peekable();
        if claimed.peek().is_none() {
            return Err(Errno::EACCES);
        }
        claimed
            .find(|output| {
                self.session
                    .owner(&state.outputs[output.slot])
                    .unwrap()
                    .buffer(handle)
                    .is_ok()
            })
            .ok_or(Errno::ENOENT)
    }

    fn claim(&self, state: &mut ControllerState, mask: u32) -> FsResult<()> {
        let available = self
            .outputs
            .iter()
            .fold(0, |bits, (_, output)| bits | (1 << output.head));
        if mask == 0 || mask & !available != 0 {
            return Err(Errno::EINVAL);
        }
        let selected = self
            .outputs
            .iter()
            .filter(|(_, output)| mask & (1 << output.head) != 0);
        if selected
            .clone()
            .any(|(_, output)| !self.session.can_claim(&state.outputs[output.slot]))
        {
            return Err(Errno::EBUSY);
        }
        for (_, output) in selected {
            self.session.claim(&mut state.outputs[output.slot]);
        }
        Ok(())
    }

    fn release_parked(&self, state: &mut ControllerState) -> Option<FsResult<()>> {
        if self.claimed_outputs(state).next().is_some() {
            return None;
        }
        let before = state.parked.len();
        state
            .parked
            .retain(|(_, owner)| owner.session != self.session.id);
        if before == state.parked.len() {
            return Some(Err(Errno::EACCES));
        }
        self.session.finish_release();
        *self.event.lock() = None;
        Some(Ok(()))
    }

    fn release(&self) -> FsResult<()> {
        let parked = self.release_parked(&mut self.controller.state.lock());
        let result = parked.unwrap_or_else(|| {
            let mut state = self.controller.idle();
            if let Some(result) = self.release_parked(&mut state) {
                return result;
            }
            let ControllerState {
                backend, outputs, ..
            } = &mut *state;
            let mut result = Ok(());
            for (_, output) in &self.outputs {
                if self.session.owner(&outputs[output.slot]).is_ok() {
                    let release = self.session.release_output(
                        backend,
                        &mut outputs[output.slot],
                        output.head,
                    );
                    result = result.and(release);
                }
            }
            *self.event.lock() = None;
            result
        });
        if result != Err(Errno::EACCES) {
            crate::scheduler::wake_io();
        }
        result
    }

    fn commit(&self, state: &mut ControllerState, record: &[u8]) -> FsResult<()> {
        let flags = abi::word(record, 0);
        let count = abi::word(record, 1) as usize;
        if flags & !abi::COMMIT_TEST_ONLY != 0 || !(1..=abi::GPU_MAX_OUTPUTS).contains(&count) {
            return Err(Errno::EINVAL);
        }
        let entries = &record[16..].as_chunks::<{ abi::GPU_ENTRY_SIZE }>().0[..count];
        let mut seen = 0;
        let mut updates = Vec::new();
        let mut slots = [0; abi::GPU_MAX_OUTPUTS];
        updates
            .try_reserve_exact(count)
            .map_err(|_| Errno::ENOMEM)?;
        for (entry, slot) in entries.iter().zip(&mut slots) {
            let output = self.output(abi::word(entry, 0))?;
            let bit = 1 << output.head;
            if seen & bit != 0 || abi::word(entry, 3) != 0 {
                return Err(Errno::EINVAL);
            }
            seen |= bit;
            *slot = output.slot;
            let owner = self.session.owner(&state.outputs[*slot])?;
            let handle = abi::word(entry, 2);
            let id = abi::word(entry, 1);
            let (mode, pixels) = owner.prepare(id, Self::mode(state, output, id)?, handle)?;
            updates.push(ScanoutUpdate {
                head: output.head,
                handle,
                mode,
                pixels,
                damage: None,
            });
        }
        if flags == abi::COMMIT_TEST_ONLY {
            return Ok(());
        }
        let mut event = self.event.lock();
        if event.is_some() || self.asynchronous.lock().outstanding != 0 {
            return Err(Errno::EAGAIN);
        }
        state.backend.gpu()?.commit(&updates)?;
        drop(updates);
        let mut completion = [0; abi::GPU_EVENT_SIZE];
        abi::set_wide(&mut completion, 0, abi::wide(record, 8));
        abi::set_words(&mut completion[8..], &[count as u32]);
        let event_entries = completion[16..]
            .as_chunks_mut::<{ abi::GPU_ENTRY_SIZE }>()
            .0;
        for ((entry, slot), event_entry) in entries.iter().zip(slots).zip(event_entries) {
            let head = abi::word(entry, 0);
            let handle = abi::word(entry, 2);
            let retired = self
                .session
                .owner_mut(&mut state.outputs[slot])
                .unwrap()
                .activate(handle);
            abi::set_words(event_entry, &[head, handle, retired]);
        }
        *event = Some(completion);
        Ok(())
    }

    fn submit(&self, state: &mut ControllerState, record: &[u8]) -> FsResult<()> {
        let flags = abi::word(record, 0);
        let count = abi::word(record, 1) as usize;
        if flags & !abi::COMMIT_TEST_ONLY != 0 || !(1..=abi::GPU_MAX_OUTPUTS).contains(&count) {
            return Err(Errno::EINVAL);
        }
        let generation = abi::wide(record, 16);
        if generation != state.generation {
            return Err(Errno::EAGAIN);
        }
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|_| Errno::ENOMEM)?;
        let mut seen = 0;
        for entry in record[24..]
            .as_chunks::<{ abi::GPU_SUBMIT_ENTRY_SIZE }>()
            .0
            .iter()
            .take(count)
        {
            let output = self.output(abi::word(entry, 0))?;
            let bit = 1 << output.head;
            if seen & bit != 0 {
                return Err(Errno::EINVAL);
            }
            seen |= bit;
            let owner = self.session.owner(&state.outputs[output.slot])?;
            let mode = abi::word(entry, 1);
            let handle = abi::word(entry, 2);
            let options = abi::word(entry, 3);
            let coordinates = [4, 5, 6, 7].map(|index| abi::word(entry, index) as usize);
            let frame = match options {
                abi::UPDATE_DISABLE if mode == 0 && handle == 0 && coordinates == [0; 4] => None,
                0 | abi::UPDATE_DAMAGE => {
                    if state.host[output.head as usize].is_none() {
                        return Err(Errno::ENODEV);
                    }
                    let (mode, pixels) =
                        owner.prepare(mode, Self::mode(state, output, mode)?, handle)?;
                    let [x, y, width, height] = coordinates;
                    let damage = if options == abi::UPDATE_DAMAGE {
                        if width == 0
                            || height == 0
                            || x.checked_add(width)
                                .is_none_or(|end| end > mode.width as usize)
                            || y.checked_add(height)
                                .is_none_or(|end| end > mode.height as usize)
                        {
                            return Err(Errno::EINVAL);
                        }
                        Some(Rect {
                            x,
                            y,
                            width,
                            height,
                        })
                    } else {
                        if coordinates != [0; 4] {
                            return Err(Errno::EINVAL);
                        }
                        None
                    };
                    Some(Frame {
                        mode,
                        pixels: pixels.clone(),
                        damage,
                    })
                }
                _ => return Err(Errno::EINVAL),
            };
            entries.push(Entry {
                slot: output.slot,
                head: output.head,
                handle,
                frame,
            });
        }
        if flags == abi::COMMIT_TEST_ONLY {
            return Ok(());
        }
        let mut results = self.asynchronous.lock();
        if !queue_has_room(state)
            || results.outstanding == abi::GPU_ASYNC_DEPTH
            || self.event.lock().is_some()
        {
            return Err(Errno::EAGAIN);
        }
        let reserved = results.outstanding - results.ready.len() + 1;
        results
            .ready
            .try_reserve(reserved)
            .map_err(|_| Errno::ENOMEM)?;
        state.pending.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        results.outstanding += 1;
        state.pending.push_back(Submission {
            entries,
            cookie: abi::wide(record, 8),
            session: self.session.id,
            generation,
            results: self.asynchronous.clone(),
        });
        Ok(())
    }

    fn execute(
        &self,
        state: &mut ControllerState,
        request: u64,
        record: &mut [u8],
    ) -> FsResult<u64> {
        match request {
            abi::GPU_INFO => {
                let mut caps = abi::CAP_MODESET | abi::CAP_ASYNC;
                if state.backend.failed() {
                    caps |= abi::CAP_FAILED;
                }
                if state.backend.render_driver().is_some() {
                    caps |= abi::CAP_VIRGL;
                }
                let output = &self.outputs[0].1;
                encode_info(
                    record,
                    [
                        abi::GPU_ABI_VERSION,
                        self.index as u32,
                        caps,
                        pci_word(output.address),
                        self.outputs.len() as u32,
                        0,
                        0,
                        0,
                    ],
                    output.name,
                );
                return Ok(0);
            }
            abi::GPU_OUTPUT => {
                let (index, output) = self
                    .outputs
                    .get(abi::word(record, 0) as usize)
                    .ok_or(Errno::EINVAL)?;
                abi::set_words(record, &[output.head, 0]);
                query_output(output, *index, state, &mut record[8..]);
                return Ok(0);
            }
            abi::GPU_MODE => {
                let output = self.output(abi::word(record, 0))?;
                let mode = Self::mode(state, output, abi::word(record, 1))?;
                query_mode(mode, &mut record[4..]);
                return Ok(0);
            }
            abi::GPU_TOPOLOGY => {
                abi::set_wide(record, 0, state.generation);
                let enabled = state.backend.enabled_heads();
                for (ordinal, (_, output)) in self.outputs.iter().enumerate() {
                    let host = state.host[output.head as usize];
                    let (width, height) = host.unwrap_or_default();
                    let mut flags = 0;
                    if host.is_some() {
                        flags |= abi::OUTPUT_CONNECTED;
                        if enabled & (1 << output.head) != 0 {
                            flags |= abi::OUTPUT_ENABLED;
                        }
                    }
                    let start = 8 + ordinal * abi::GPU_ENTRY_SIZE;
                    abi::set_words(&mut record[start..], &[output.head, flags, width, height]);
                }
                self.observed_generation
                    .store(state.generation, Ordering::Relaxed);
                return Ok(0);
            }
            abi::GPU_RESULT => {
                let mut results = self.asynchronous.lock();
                if let Some(event) = results.ready.pop_front() {
                    record.copy_from_slice(&event);
                    results.outstanding -= 1;
                    return Ok(0);
                }
                return Err(if results.outstanding != 0 {
                    Errno::EAGAIN
                } else if state.backend.failed() {
                    Errno::EIO
                } else if self.session.is_released() {
                    Errno::EACCES
                } else {
                    Errno::EAGAIN
                });
            }
            _ => {}
        }
        if state.backend.failed() {
            return Err(Errno::EIO);
        }
        if !crate::drivers::seat::permits(self.session.seat) {
            return Err(Errno::EACCES);
        }
        match request {
            abi::GPU_CLAIM => self.claim(state, abi::word(record, 0))?,
            abi::GPU_ALLOCATE => {
                let output = self.output(abi::word(record, 0))?;
                let id = abi::word(record, 1);
                let mode = Self::mode(state, output, id)?;
                let owner = self.session.owner_mut(&mut state.outputs[output.slot])?;
                return self.session.allocate(&output.native, owner, id, mode);
            }
            abi::GPU_BUFFER => {
                let handle = abi::word(record, 0);
                let output = self.buffer_output(state, handle)?;
                let buffer = self
                    .session
                    .owner(&state.outputs[output.slot])?
                    .buffer(handle)?;
                abi::set_words(record, &[output.head, 0]);
                buffer.encode(&mut record[8..]);
            }
            abi::DESTROY => {
                let handle = abi::word(record, 0);
                let output = self.buffer_output(state, handle)?;
                let (slot, head) = (output.slot, output.head);
                let owner = self.session.owner_mut(&mut state.outputs[slot])?;
                owner.destroy(&mut state.backend, head, handle)?;
            }
            abi::GPU_COMMIT => self.commit(state, record)?,
            abi::GPU_SUBMIT => self.submit(state, record)?,
            _ => return Err(Errno::ENOTTY),
        }
        Ok(0)
    }
}

impl Inode for GpuFile {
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
        let result = if request == abi::DESTROY
            || (request == abi::GPU_COMMIT && abi::word(record, 0) == 0)
        {
            self.execute(&mut self.controller.idle(), request, record)
        } else {
            self.execute(&mut self.controller.state.lock(), request, record)
        };
        if result == Err(Errno::EIO)
            || (request == abi::GPU_COMMIT && result.is_ok() && abi::word(record, 0) == 0)
            || (matches!(request, abi::GPU_SUBMIT | abi::GPU_RESULT) && result.is_ok())
        {
            crate::scheduler::wake_io();
        }
        result
    }

    fn mmap(&self, offset: u64, length: u64) -> FsResult<DeviceMapping> {
        let state = self.controller.state.lock();
        if state.backend.failed() {
            return Err(Errno::EIO);
        }
        let handle = mapping_handle(offset)?;
        let output = self.buffer_output(&state, handle)?;
        self.session
            .owner(&state.outputs[output.slot])?
            .buffer(handle)?
            .mapping(length)
    }

    fn poll_events(&self) -> i16 {
        let state = self.controller.state.lock();
        let legacy = self.event.lock().is_some();
        let results = self.asynchronous.lock();
        let mut events = self.session.poll_events(legacy, state.backend.failed());
        let generation = self.observed_generation.load(Ordering::Relaxed);
        if generation != 0 && generation != state.generation {
            events |= POLLPRI;
        }
        if !results.ready.is_empty() {
            events |= POLLIN;
        }
        if !legacy
            && !state.backend.failed()
            && queue_has_room(&state)
            && crate::drivers::seat::permits(self.session.seat)
            && results.outstanding < abi::GPU_ASYNC_DEPTH
            && self.claimed_outputs(&state).next().is_some()
        {
            events |= POLLOUT;
        }
        events
    }

    fn read_stream(&self, record: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        read_event(record, nonblocking, || {
            let state = self.controller.state.lock();
            if let Some(event) = self.event.lock().take() {
                return Ok(Some(event));
            }
            if state.backend.failed() {
                return Err(Errno::EIO);
            }
            if self.claimed_outputs(&state).next().is_none() {
                return Err(Errno::EACCES);
            }
            Ok(None)
        })
    }
}

impl Drop for GpuFile {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

#[derive(Default)]
struct AsyncResults {
    outstanding: usize,
    ready: VecDeque<[u8; abi::GPU_RESULT_SIZE]>,
}

struct Frame {
    mode: ScanoutMode,
    pixels: Arc<ScanoutPixels>,
    damage: Option<Rect>,
}

struct Entry {
    slot: usize,
    head: u32,
    handle: u32,
    frame: Option<Frame>,
}

pub(super) struct Submission {
    entries: Vec<Entry>,
    cookie: u64,
    session: u64,
    generation: u64,
    results: Arc<SpinMutex<AsyncResults>>,
}

impl Submission {
    fn apply(&self, backend: &mut Backend) -> FsResult<()> {
        let mut updates = Vec::new();
        let mut disabled = Vec::new();
        updates
            .try_reserve_exact(self.entries.len())
            .map_err(|_| Errno::ENOMEM)?;
        disabled
            .try_reserve_exact(self.entries.len())
            .map_err(|_| Errno::ENOMEM)?;
        for entry in &self.entries {
            if let Some(frame) = &entry.frame {
                updates.push(ScanoutUpdate {
                    head: entry.head,
                    handle: entry.handle,
                    mode: frame.mode,
                    pixels: &frame.pixels,
                    damage: frame.damage,
                });
            } else {
                disabled.push(entry.head);
            }
        }
        backend.gpu()?.apply(&updates, &disabled)
    }

    fn complete(self, state: &mut ControllerState, result: FsResult<()>) {
        let mut event = [0; abi::GPU_RESULT_SIZE];
        abi::set_wide(&mut event, 0, self.cookie);
        abi::set_wide(&mut event, 8, crate::time::now_ns());
        abi::set_words(
            &mut event[16..],
            &[
                result.err().map_or(0, |error| error.code() as u32),
                self.entries.len() as u32,
            ],
        );
        for (entry, record) in self
            .entries
            .iter()
            .zip(event[24..].as_chunks_mut::<{ abi::GPU_ENTRY_SIZE }>().0)
        {
            let retired = if result.is_ok() {
                let owner = state.outputs[entry.slot]
                    .owner
                    .as_mut()
                    .expect("queued output owner");
                debug_assert_eq!(owner.session, self.session);
                owner.activate(entry.handle)
            } else {
                0
            };
            abi::set_words(record, &[entry.head, entry.handle, retired]);
        }
        self.results.lock().ready.push_back(event);
    }
}

fn queue_has_room(state: &ControllerState) -> bool {
    state.pending.len() + usize::from(matches!(state.backend, Backend::Busy { .. }))
        < abi::GPU_ASYNC_DEPTH
}

pub fn start() {
    let count = DISPLAYS.lock().gpus.len();
    for _ in 0..count {
        crate::scheduler::spawn_kernel_task(worker, "gpu-present");
    }
}

fn worker() -> ! {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let controller = DISPLAYS.lock().gpus[NEXT.fetch_add(1, Ordering::Relaxed)]
        .1
        .clone();
    let mut next_probe = crate::time::now_ns().saturating_add(50_000_000);
    loop {
        let (mut backend, submission) = crate::scheduler::wait_io(|| {
            let mut state = controller.state.lock();
            if state.pending.is_empty() && crate::time::now_ns() < next_probe {
                return ControlFlow::Continue(Some(next_probe));
            }
            let submission = state.pending.pop_front();
            let snapshot = Backend::Busy {
                render: state.backend.render_driver(),
                enabled: state.backend.enabled_heads(),
            };
            let backend = core::mem::replace(&mut state.backend, snapshot);
            ControlFlow::Break((backend, submission))
        });
        #[cfg(feature = "user-test")]
        if submission.is_some()
            && let Ok(driver) = backend.gpu()
        {
            driver.delay_async();
        }
        let host = backend.gpu().and_then(|driver| driver.topology());
        let generation = {
            let mut state = controller.state.lock();
            if let Ok(Some(host)) = host
                && host != state.host
            {
                state.host = host;
                state.generation += 1;
            }
            state.generation
        };
        let completion = submission.map(|submission| {
            let result = if submission.generation == generation {
                submission.apply(&mut backend)
            } else {
                Err(Errno::EAGAIN)
            };
            (submission, result)
        });
        {
            let mut state = controller.state.lock();
            state.backend = backend;
            if let Some((submission, result)) = completion {
                submission.complete(&mut state, result);
            }
        }
        next_probe = crate::time::now_ns().saturating_add(50_000_000);
        crate::scheduler::wake_io();
    }
}
