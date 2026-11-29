//! Unix-style pseudoterminals exposed by devfs.

use super::credentials::{Credentials, Permissions};
use super::file::OpenFlags;
use super::terminal::{Sessions, Terminal, TerminalLock, TerminalState};
use super::{DirEntry, Errno, FsResult, Inode, InodeKind, Stat};
use crate::process::Job;
#[cfg(not(host_model))]
use crate::task::{ProcessId, WaitQueue};
use alloc::collections::VecDeque;
use alloc::string::ToString;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;

const MAX_PAIRS: usize = 64;
const QUEUE_CAPACITY: usize = 16 * 1024;

#[cfg(not(host_model))]
static IO_WAIT: TerminalLock<WaitQueue> =
    TerminalLock::new(WaitQueue::new(crate::scheduler::PTY_IO_WAIT_ID));
#[cfg(not(host_model))]
static MOUNTED_PTS: TerminalLock<Option<Arc<PtyDirectory>>> = TerminalLock::new(None);

pub(crate) fn wake_io() {
    #[cfg(not(host_model))]
    crate::scheduler::wake_all(&IO_WAIT);
}

#[cfg(not(host_model))]
pub(crate) fn detach_session(session: ProcessId) {
    let Some(directory) = MOUNTED_PTS.lock().clone() else {
        return;
    };
    if !directory.sessions.contains(session) {
        return;
    }
    for pair in directory.live_pairs() {
        let mut state = pair.state.lock();
        if state
            .terminal
            .foreground
            .is_some_and(|job| job.session == session)
        {
            state.terminal.detach();
            state.flush_input();
            drop(state);
            wake_io();
            break;
        }
    }
}

pub(super) struct PtyDirectory {
    fs_id: u64,
    sessions: Arc<Sessions>,
    registry: TerminalLock<Registry>,
}

struct Registry {
    next: u32,
    pairs: Vec<Weak<PtyPair>>,
}

impl PtyDirectory {
    pub(super) fn new(fs_id: u64, sessions: Arc<Sessions>) -> Arc<Self> {
        let directory = Arc::new(Self {
            fs_id,
            sessions,
            registry: TerminalLock::new(Registry {
                next: 0,
                pairs: Vec::new(),
            }),
        });
        #[cfg(not(host_model))]
        {
            *MOUNTED_PTS.lock() = Some(directory.clone());
        }
        directory
    }

    fn live_pairs(&self) -> Vec<Arc<PtyPair>> {
        self.registry
            .lock()
            .pairs
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }

    fn allocate(&self, owner: &Credentials) -> FsResult<Arc<PtyPair>> {
        let mut registry = self.registry.lock();
        registry.pairs.retain(|pair| pair.strong_count() != 0);
        if registry.pairs.len() >= MAX_PAIRS {
            return Err(Errno::ENOSPC);
        }
        let number = registry.next;
        registry.next = number.checked_add(1).ok_or(Errno::ENOSPC)?;
        let pair = Arc::new(PtyPair {
            fs_id: self.fs_id,
            number,
            state: TerminalLock::new(PtyState {
                permissions: Permissions::new(owner.uid, owner.gid, 0o600),
                terminal: TerminalState::new(self.sessions.clone()),
                locked: true,
                master_open: true,
                slave_opened: false,
                slave_count: 0,
                input: VecDeque::new(),
                input_paused: false,
                output: VecDeque::new(),
                pending_echo: VecDeque::new(),
            }),
        });
        registry.pairs.push(Arc::downgrade(&pair));
        Ok(pair)
    }
}

impl Inode for PtyDirectory {
    fn stat(&self) -> Stat {
        Stat {
            ino: 9,
            fs_id: self.fs_id,
            kind: InodeKind::Directory,
            size: 0,
            nlink: 2,
            mtime_ns: 0,
            permissions: Permissions::root(0o755),
        }
    }

    fn lookup(&self, name: &str) -> FsResult<Arc<dyn Inode>> {
        let number = name.parse::<u32>().map_err(|_| Errno::ENOENT)?;
        if name != number.to_string() {
            return Err(Errno::ENOENT);
        }
        self.live_pairs()
            .into_iter()
            .find(|pair| pair.number == number && pair.state.lock().master_open)
            .map(|pair| Arc::new(PtySlaveNode(pair)) as Arc<dyn Inode>)
            .ok_or(Errno::ENOENT)
    }

    fn entries(&self) -> FsResult<Vec<DirEntry>> {
        Ok(self
            .live_pairs()
            .into_iter()
            .filter(|pair| pair.state.lock().master_open)
            .map(|pair| DirEntry {
                name: pair.number.to_string(),
                ino: pair.slave_ino(),
                kind: InodeKind::CharDevice,
            })
            .collect())
    }

    fn create(&self, _: &str, _: InodeKind, _: Permissions) -> FsResult<Arc<dyn Inode>> {
        Err(Errno::EROFS)
    }

    fn unlink(&self, _: &str) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    fn rmdir(&self, _: &str) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    fn rename(&self, _: &str, _: &Arc<dyn Inode>, _: &str) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(super) struct PtyMux {
    directory: Arc<PtyDirectory>,
    permissions: TerminalLock<Permissions>,
}

impl PtyMux {
    pub(super) fn new(directory: Arc<PtyDirectory>) -> Self {
        Self {
            directory,
            permissions: TerminalLock::new(Permissions::root(0o666)),
        }
    }
}

impl Inode for PtyMux {
    fn stat(&self) -> Stat {
        character_stat(self.directory.fs_id, 8, *self.permissions.lock(), 1)
    }

    fn update_permissions(
        &self,
        change: &dyn Fn(&mut Permissions) -> FsResult<()>,
    ) -> FsResult<()> {
        change(&mut self.permissions.lock())
    }

    fn open(
        &self,
        flags: OpenFlags,
        credentials: &Credentials,
    ) -> FsResult<Option<Arc<dyn Inode>>> {
        if !flags.contains(OpenFlags::READ_WRITE) {
            return Err(Errno::EINVAL);
        }
        let pair = self.directory.allocate(credentials)?;
        Ok(Some(Arc::new(PtyMaster {
            pair,
            stat: self.stat(),
        })))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn character_stat(fs_id: u64, ino: u64, permissions: Permissions, nlink: u32) -> Stat {
    Stat {
        ino,
        fs_id,
        kind: InodeKind::CharDevice,
        size: 0,
        nlink,
        mtime_ns: 0,
        permissions,
    }
}

struct PtyPair {
    fs_id: u64,
    number: u32,
    state: TerminalLock<PtyState>,
}

impl PtyPair {
    fn slave_ino(&self) -> u64 {
        10 + u64::from(self.number)
    }

    fn slave_stat(&self) -> Stat {
        let state = self.state.lock();
        character_stat(
            self.fs_id,
            self.slave_ino(),
            state.permissions,
            u32::from(state.master_open),
        )
    }

    /// Check readiness and transfer under the same lock. A blocked operation
    /// holds its open file alive but releases every lock before scheduling.
    fn transfer(
        &self,
        mut operation: impl FnMut(&mut PtyState) -> Option<FsResult<usize>>,
    ) -> FsResult<usize> {
        #[cfg(not(host_model))]
        {
            let mut result = None;
            crate::scheduler::wait_event(&IO_WAIT, || {
                result = if crate::scheduler::termination_pending().is_some() {
                    Some(Err(Errno::EINTR))
                } else {
                    operation(&mut self.state.lock())
                };
                result.is_some()
            });
            wake_io();
            result.expect("PTY wait finished without a result")
        }
        #[cfg(host_model)]
        operation(&mut self.state.lock()).unwrap_or(Err(Errno::EAGAIN))
    }
}

struct PtyState {
    permissions: Permissions,
    terminal: TerminalState,
    locked: bool,
    master_open: bool,
    slave_opened: bool,
    slave_count: usize,
    input: VecDeque<u8>,
    // Wait for another slave read after each record, leaving typeahead
    // untouched if the application flushes before its next read.
    input_paused: bool,
    output: VecDeque<u8>,
    // One editing action can generate more echo than fits in the output
    // queue (e.g. erasing a whole line of tabs). Finish it before pumping
    // any more input or accepting slave output.
    pending_echo: VecDeque<u8>,
}

impl PtyState {
    fn flush_input(&mut self) {
        self.input.clear();
        self.input_paused = false;
        self.terminal.discipline.flush_input();
    }

    fn pump_input(&mut self) {
        let mut echo = Vec::new();
        loop {
            while self.output.len() < QUEUE_CAPACITY {
                let Some(byte) = self.pending_echo.pop_front() else {
                    break;
                };
                self.output.push_back(byte);
            }
            if !self.pending_echo.is_empty() || self.input_paused {
                return;
            }
            let Some(byte) = self.input.pop_front() else {
                return;
            };
            self.terminal.discipline.input(byte, &mut echo);
            self.input_paused = self.terminal.discipline.has_input();
            for byte in echo.drain(..) {
                if byte == b'\n' {
                    self.pending_echo.push_back(b'\r');
                }
                self.pending_echo.push_back(byte);
            }
        }
    }

    fn master_written(&mut self, bytes: &[u8]) -> Option<FsResult<usize>> {
        if self.slave_count == 0 {
            return self.slave_opened.then_some(Err(Errno::EIO));
        }
        let mut count = 0;
        for &byte in bytes.iter().take(QUEUE_CAPACITY) {
            if let Some(job) = self.terminal.foreground.filter(|_| byte == 3) {
                self.input.clear();
                self.input_paused = false;
                self.output.clear();
                self.pending_echo.clear();
                self.terminal.interrupt(job);
                if self.terminal.echo() {
                    self.output.extend(b"^C\r\n");
                }
                #[cfg(not(host_model))]
                crate::scheduler::interrupt_group(job);
            } else {
                if self.input.len() == QUEUE_CAPACITY {
                    break;
                }
                self.input.push_back(byte);
            }
            count += 1;
        }
        if count == 0 {
            return None;
        }
        self.pump_input();
        Some(Ok(count))
    }

    fn master_read(&mut self, buffer: &mut [u8]) -> Option<FsResult<usize>> {
        if self.output.is_empty() {
            return (self.slave_opened && self.slave_count == 0).then_some(Err(Errno::EIO));
        }
        let count = buffer.len().min(self.output.len());
        for (destination, byte) in buffer.iter_mut().zip(self.output.drain(..count)) {
            *destination = byte;
        }
        self.pump_input();
        Some(Ok(count))
    }

    fn slave_read(&mut self, buffer: &mut [u8], job: Option<Job>) -> Option<FsResult<usize>> {
        if !self.master_open {
            return Some(Ok(0));
        }
        if !self.terminal.permits_read(job) {
            return Some(Err(Errno::EIO));
        }
        if self.terminal.take_interrupted_read(job) {
            return Some(Err(Errno::EINTR));
        }
        if !self.terminal.discipline.has_input() {
            self.input_paused = false;
            let queued = self.input.len();
            self.pump_input();
            if self.input.len() != queued {
                wake_io();
            }
        }
        self.terminal.discipline.read(buffer).map(Ok)
    }

    fn slave_written(&mut self, bytes: &[u8]) -> Option<FsResult<usize>> {
        if !self.master_open {
            return Some(Err(Errno::EIO));
        }
        if !self.pending_echo.is_empty() {
            return None;
        }
        let mut count = 0;
        for &byte in bytes {
            let width = if byte == b'\n' { 2 } else { 1 };
            if self.output.len() + width > QUEUE_CAPACITY {
                break;
            }
            if width == 2 {
                self.output.push_back(b'\r');
            }
            self.output.push_back(byte);
            count += 1;
        }
        (count != 0).then_some(Ok(count))
    }
}

pub(crate) struct PtyMaster {
    pair: Arc<PtyPair>,
    stat: Stat,
}

impl PtyMaster {
    pub(crate) fn number(&self) -> u32 {
        self.pair.number
    }

    pub(crate) fn lock_slave(&self, locked: bool) {
        self.pair.state.lock().locked = locked;
    }
}

impl Drop for PtyMaster {
    fn drop(&mut self) {
        let mut state = self.pair.state.lock();
        state.master_open = false;
        let foreground = state.terminal.detach();
        state.flush_input();
        state.output.clear();
        state.pending_echo.clear();
        #[cfg(not(host_model))]
        if let Some(job) = foreground {
            crate::scheduler::hangup_terminal(job);
        }
        #[cfg(host_model)]
        let _ = foreground;
        drop(state);
        wake_io();
    }
}

impl Inode for PtyMaster {
    fn stat(&self) -> Stat {
        self.stat
    }

    fn is_stream(&self) -> bool {
        true
    }

    fn read_at(&self, _: u64, buffer: &mut [u8]) -> FsResult<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        self.pair.transfer(|state| state.master_read(buffer))
    }

    fn write_at(&self, _: u64, bytes: &[u8]) -> FsResult<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        self.pair.transfer(|state| state.master_written(bytes))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct PtySlaveNode(Arc<PtyPair>);

impl Inode for PtySlaveNode {
    fn stat(&self) -> Stat {
        self.0.slave_stat()
    }

    fn update_permissions(
        &self,
        change: &dyn Fn(&mut Permissions) -> FsResult<()>,
    ) -> FsResult<()> {
        change(&mut self.0.state.lock().permissions)
    }

    fn open(&self, _: OpenFlags, _: &Credentials) -> FsResult<Option<Arc<dyn Inode>>> {
        {
            let mut state = self.0.state.lock();
            if !state.master_open {
                return Err(Errno::ENOENT);
            }
            if state.locked {
                return Err(Errno::EIO);
            }
            state.slave_count += 1;
            state.slave_opened = true;
        }
        wake_io();
        Ok(Some(Arc::new(PtySlave(self.0.clone()))))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(crate) struct PtySlave(Arc<PtyPair>);

impl Terminal for PtySlave {
    fn with_terminal<T>(
        &self,
        operation: impl FnOnce(&mut TerminalState) -> FsResult<T>,
    ) -> FsResult<T> {
        let mut state = self.0.state.lock();
        if !state.master_open {
            return Err(Errno::EIO);
        }
        let previous = state.terminal.foreground;
        let result = operation(&mut state.terminal);
        if previous != state.terminal.foreground {
            drop(state);
            wake_io();
        }
        result
    }

    fn set_echo(&self, enabled: bool, flush: bool) -> FsResult<()> {
        let mut state = self.0.state.lock();
        if !state.master_open {
            return Err(Errno::EIO);
        }
        if flush {
            state.flush_input();
        }
        state.terminal.discipline.set_echo(enabled);
        drop(state);
        wake_io();
        Ok(())
    }
}

impl Drop for PtySlave {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.slave_count -= 1;
        if state.slave_count == 0 {
            state.flush_input();
            state.terminal.interrupted_read = None;
        }
        drop(state);
        wake_io();
    }
}

impl Inode for PtySlave {
    fn stat(&self) -> Stat {
        self.0.slave_stat()
    }

    fn is_terminal(&self) -> bool {
        true
    }

    fn read_at(&self, _: u64, buffer: &mut [u8]) -> FsResult<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        #[cfg(not(host_model))]
        let current_job = crate::scheduler::current_job;
        #[cfg(host_model)]
        let current_job = || None;
        self.0
            .transfer(|state| state.slave_read(buffer, current_job()))
    }

    fn write_at(&self, _: u64, bytes: &[u8]) -> FsResult<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        self.0.transfer(|state| state.slave_written(bytes))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
