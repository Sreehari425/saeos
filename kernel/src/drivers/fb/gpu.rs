//! GPU-scoped display sessions. They lease the same outputs as the per-output API.

use super::native::{
    Session, encode_info, mapping_handle, pci_word, query_mode, query_output, read_event,
};
use super::{Controller, ControllerState, DISPLAYS, Registered};
use crate::fs::inode::DeviceMapping;
use crate::fs::{Errno, FsResult, Inode, Stat};
use crate::sync::SpinMutex;
use crate::syscall::abi::display as abi;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;

struct GpuFile {
    stat: Stat,
    index: usize,
    controller: Arc<Controller>,
    // Ordered by head ID. Each pair contains the legacy display index.
    outputs: Vec<(usize, Arc<Registered>)>,
    session: Session,
    // Always accessed with the controller lock held.
    event: SpinMutex<Option<[u8; abi::GPU_EVENT_SIZE]>>,
}

pub(crate) fn open(index: usize, stat: Stat) -> FsResult<Arc<dyn Inode>> {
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
        session: Session::new(),
        event: SpinMutex::new(None),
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

    fn release(&self) -> FsResult<()> {
        let result = {
            let mut state = self.controller.state.lock();
            if self.claimed_outputs(&state).next().is_none() {
                return Err(Errno::EACCES);
            }
            let ControllerState { backend, outputs } = &mut *state;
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
        };
        crate::scheduler::wake_io();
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
            updates.push(owner.prepare(output, abi::word(entry, 1), abi::word(entry, 2))?);
        }
        if flags == abi::COMMIT_TEST_ONLY {
            return Ok(());
        }
        let mut event = self.event.lock();
        if event.is_some() {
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

    fn execute(
        &self,
        state: &mut ControllerState,
        request: u64,
        record: &mut [u8],
    ) -> FsResult<u64> {
        match request {
            abi::GPU_INFO => {
                let mut caps = abi::CAP_MODESET;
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
                return query_mode(&output.native, &mut record[4..]).map(|()| 0);
            }
            _ => {}
        }
        if state.backend.failed() {
            return Err(Errno::EIO);
        }
        match request {
            abi::GPU_CLAIM => self.claim(state, abi::word(record, 0))?,
            abi::GPU_ALLOCATE => {
                let output = self.output(abi::word(record, 0))?;
                let owner = self.session.owner_mut(&mut state.outputs[output.slot])?;
                return self
                    .session
                    .allocate(&output.native, owner, abi::word(record, 1));
            }
            abi::GPU_BUFFER => {
                let handle = abi::word(record, 0);
                let output = self.buffer_output(state, handle)?;
                let buffer = self
                    .session
                    .owner(&state.outputs[output.slot])?
                    .buffer(handle)?;
                abi::set_words(record, &[output.head, 0]);
                buffer.encode(&output.native, &mut record[8..])?;
            }
            abi::DESTROY => {
                let handle = abi::word(record, 0);
                let output = self.buffer_output(state, handle)?;
                let (slot, head) = (output.slot, output.head);
                let owner = self.session.owner_mut(&mut state.outputs[slot])?;
                owner.destroy(&mut state.backend, head, handle)?;
            }
            abi::GPU_COMMIT => self.commit(state, record)?,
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
        let result = self.execute(&mut self.controller.state.lock(), request, record);
        if result == Err(Errno::EIO)
            || (request == abi::GPU_COMMIT && result.is_ok() && abi::word(record, 0) == 0)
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
        self.session
            .poll_events(self.event.lock().is_some(), state.backend.failed())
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
