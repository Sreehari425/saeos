//! Unix-style pseudoterminals exposed by devfs.

use super::credentials::{Credentials, Permissions};
use super::file::OpenFlags;
use super::readiness::*;
use crate::syscall::abi::{TERMIOS_SIZE, WINSIZE_SIZE, terminal_window_size};
use core::ops::ControlFlow;

mod modes;
use super::terminal::{ControllingTty, Sessions, Terminal, TerminalLock, TerminalState};
use super::{DirEntry, Errno, FsResult, Inode, InodeKind, Stat};
use crate::process::Job;
use crate::task::ProcessId;
use alloc::collections::VecDeque;
use alloc::string::ToString;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
use modes::Settings;
pub(crate) use modes::{ReadTimer, Settings as TermiosSettings};

const MAX_PAIRS: usize = 64;
const QUEUE_CAPACITY: usize = 16 * 1024;
// Keep PTY inode identities above the fixed devfs inode numbers.
const FIRST_PTY_INO: u64 = 1 << 34;

#[cfg(not(host_model))]
static MOUNTED_PTS: TerminalLock<Option<Arc<PtyDirectory>>> = TerminalLock::new(None);

fn wake_io() {
    #[cfg(not(host_model))]
    crate::scheduler::wake_io();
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
    next_ino: u64,
    pairs: [Weak<PtyPair>; MAX_PAIRS],
}

impl PtyDirectory {
    pub(super) fn new(fs_id: u64, sessions: Arc<Sessions>) -> Arc<Self> {
        let directory = Arc::new(Self {
            fs_id,
            sessions,
            registry: TerminalLock::new(Registry {
                next_ino: FIRST_PTY_INO,
                pairs: [const { Weak::new() }; MAX_PAIRS],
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
        let slot = registry
            .pairs
            .iter()
            .position(|pair| pair.strong_count() == 0)
            .ok_or(Errno::ENOSPC)?;
        let ino = registry.next_ino;
        registry.next_ino = ino.checked_add(1).ok_or(Errno::ENOSPC)?;
        let pair = Arc::new(PtyPair {
            fs_id: self.fs_id,
            number: slot as u32,
            ino,
            state: TerminalLock::new(PtyState {
                permissions: Permissions::new(owner.uid, owner.gid, 0o600),
                terminal: TerminalState::new(self.sessions.clone()),
                settings: Settings::default_pty(),
                window: terminal_window_size(),
                raw_ready: VecDeque::new(),
                locked: true,
                master_open: true,
                slave_opened: false,
                slave_count: 0,
                input: VecDeque::new(),
                input_paused: false,
                output: VecDeque::new(),
                pending_echo: VecDeque::new(),
                output_col: 0,
                output_stopped: false,
            }),
        });
        registry.pairs[slot] = Arc::downgrade(&pair);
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
        let pair = self
            .registry
            .lock()
            .pairs
            .get(number as usize)
            .and_then(Weak::upgrade);
        pair.filter(|pair| pair.state.lock().master_open)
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
                ino: pair.ino,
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

pub(super) struct PtyPair {
    fs_id: u64,
    number: u32,
    ino: u64,
    state: TerminalLock<PtyState>,
}

impl PtyPair {
    pub(super) fn open_controlling(self: &Arc<Self>) -> FsResult<Arc<dyn Inode>> {
        {
            let mut state = self.state.lock();
            if !state.master_open {
                return Err(Errno::ENXIO);
            }
            state.slave_count += 1;
            state.slave_opened = true;
        }
        wake_io();
        Ok(Arc::new(PtySlave(self.clone())))
    }

    fn slave_stat(&self) -> Stat {
        let state = self.state.lock();
        character_stat(
            self.fs_id,
            self.ino,
            state.permissions,
            u32::from(state.master_open),
        )
    }

    fn transfer(
        nonblocking: bool,
        mut operation: impl FnMut() -> Option<FsResult<usize>>,
    ) -> FsResult<usize> {
        let result = wait(|| {
            if signal_pending() {
                return ControlFlow::Break(Err(Errno::EINTR));
            }
            match operation() {
                Some(result) => ControlFlow::Break(result),
                None if nonblocking => ControlFlow::Break(Err(Errno::EAGAIN)),
                None => ControlFlow::Continue(None),
            }
        });
        if result.is_ok() {
            wake_io();
        }
        result
    }

    fn window(&self) -> FsResult<[u8; WINSIZE_SIZE]> {
        let state = self.state.lock();
        state.master_open.then_some(state.window).ok_or(Errno::EIO)
    }

    fn set_window(&self, window: [u8; WINSIZE_SIZE]) -> FsResult<()> {
        let foreground = {
            let mut state = self.state.lock();
            if !state.master_open {
                return Err(Errno::EIO);
            }
            if state.window == window {
                return Ok(());
            }
            state.window = window;
            state.terminal.foreground
        };
        if let Some(job) = foreground {
            #[cfg(not(host_model))]
            crate::scheduler::resize_group(job);
            #[cfg(host_model)]
            let _ = job;
        }
        Ok(())
    }
}

fn wait(check: impl FnMut() -> ControlFlow<FsResult<usize>, Option<u64>>) -> FsResult<usize> {
    #[cfg(not(host_model))]
    return crate::scheduler::wait_io(check);
    #[cfg(host_model)]
    match {
        let mut check = check;
        check()
    } {
        ControlFlow::Break(result) => result,
        ControlFlow::Continue(_) => Err(Errno::EAGAIN),
    }
}

fn signal_pending() -> bool {
    #[cfg(not(host_model))]
    return crate::scheduler::signal_pending();
    #[cfg(host_model)]
    false
}

fn now() -> u64 {
    #[cfg(not(host_model))]
    return crate::time::now_ns();
    #[cfg(host_model)]
    0
}

#[derive(Clone, Copy)]
struct InputByte {
    value: u8,
    arrived: u64,
}

struct PtyState {
    permissions: Permissions,
    terminal: TerminalState,
    settings: Settings,
    window: [u8; WINSIZE_SIZE],
    locked: bool,
    master_open: bool,
    slave_opened: bool,
    slave_count: usize,
    input: VecDeque<InputByte>,
    raw_ready: VecDeque<InputByte>,
    // Stop at one cooked record, leaving typeahead available to TCSETSF.
    input_paused: bool,
    output: VecDeque<u8>,
    // Finish a pending echo before processing later input or slave output.
    pending_echo: VecDeque<u8>,
    output_col: usize,
    output_stopped: bool,
}

impl PtyState {
    fn flush_input(&mut self) {
        self.input.clear();
        self.raw_ready.clear();
        self.input_paused = false;
        self.terminal.discipline.flush_input();
    }

    fn set_settings(&mut self, settings: Settings, flush: bool) {
        if flush {
            self.flush_input();
        } else if self.settings.canonical() != settings.canonical() {
            if settings.canonical() {
                self.terminal
                    .discipline
                    .queue_record(self.raw_ready.drain(..).map(|byte| byte.value).collect());
                self.input_paused = self.terminal.discipline.has_input();
            } else {
                let arrived = now();
                self.raw_ready.extend(
                    self.terminal
                        .discipline
                        .take_unread()
                        .into_iter()
                        .map(|value| InputByte { value, arrived }),
                );
                self.input_paused = false;
            }
        }
        if !settings.ixon() {
            self.output_stopped = false;
        }
        self.settings = settings;
        self.terminal.discipline.set_echo(settings.echo());
        self.pump_input();
    }

    fn echo_output(&mut self, echo: &[u8]) {
        let mut processed = Vec::with_capacity(echo.len());
        self.settings
            .process_output(echo, &mut self.output_col, &mut processed);
        self.pending_echo.extend(processed);
    }

    fn pump_input(&mut self) {
        let mut echo = Vec::new();
        loop {
            while !self.output_stopped && self.output.len() < QUEUE_CAPACITY {
                let Some(byte) = self.pending_echo.pop_front() else {
                    break;
                };
                self.output.push_back(byte);
            }
            if !self.pending_echo.is_empty()
                || self.input_paused
                || self.raw_ready.len() >= QUEUE_CAPACITY
            {
                return;
            }
            let Some(byte) = self.input.pop_front() else {
                return;
            };
            let Some(value) = self.settings.map_input(byte.value) else {
                continue;
            };
            if self.settings.canonical() {
                self.terminal
                    .discipline
                    .input_canonical(value, &mut echo, self.settings.editing());
                self.input_paused = self.terminal.discipline.has_input();
            } else {
                self.raw_ready.push_back(InputByte { value, ..byte });
                if self.settings.echo() {
                    echo.push(value);
                }
            }
            self.echo_output(&echo);
            echo.clear();
        }
    }

    fn master_written(
        &mut self,
        bytes: &[u8],
        signaled: &mut Option<(Job, i32)>,
    ) -> Option<FsResult<usize>> {
        if self.slave_count == 0 {
            return self.slave_opened.then_some(Err(Errno::EIO));
        }
        let arrived = now();
        let mut count = 0;
        for &byte in bytes.iter().take(QUEUE_CAPACITY) {
            let literal = self.settings.canonical() && self.terminal.discipline.is_literal_next();
            if !literal && self.settings.ixon() {
                if self.settings.is_stop(byte) {
                    self.output_stopped = true;
                    count += 1;
                    continue;
                }
                if self.settings.is_start(byte) {
                    self.output_stopped = false;
                    count += 1;
                    continue;
                }
                if self.output_stopped && self.settings.ixany() {
                    self.output_stopped = false;
                }
            }
            if !literal
                && let Some(value) = self.settings.map_input(byte)
                && let Some(sig) = self.settings.signal_for(value)
            {
                self.output_stopped = false;
                if !self.settings.noflsh() {
                    self.flush_input();
                    self.output.clear();
                    self.pending_echo.clear();
                }
                if let Some(job) = self.terminal.foreground {
                    if !self.settings.noflsh() {
                        self.terminal.interrupt(job);
                    }
                    *signaled = Some((job, sig));
                }
                if self.settings.echo() {
                    if self.settings.echoctl() && value < 32 {
                        self.echo_output(&[b'^', value + 64, b'\n']);
                    } else if self.settings.echoctl() && value == 127 {
                        self.echo_output(b"^?\n");
                    } else {
                        self.echo_output(&[value, b'\n']);
                    }
                }
            } else {
                if !self.input_space() {
                    break;
                }
                self.input.push_back(InputByte {
                    value: byte,
                    arrived,
                });
            }
            count += 1;
        }
        if count == 0 {
            return None;
        }
        self.pump_input();
        Some(Ok(count))
    }

    fn input_space(&self) -> bool {
        self.input.len() + self.raw_ready.len() < QUEUE_CAPACITY
    }

    fn master_events(&self) -> i16 {
        let mut events = 0;
        if !self.output.is_empty() {
            events |= POLLIN;
        }
        if self.slave_count != 0 && self.input_space() {
            events |= POLLOUT;
        }
        if self.slave_opened && self.slave_count == 0 {
            events |= POLLHUP;
        }
        events
    }

    fn slave_events(&mut self, job: Option<Job>) -> i16 {
        if !self.master_open {
            return POLLIN | POLLHUP;
        }
        let mut events = 0;
        if self.terminal.permits_read(job) {
            if self.settings.canonical() {
                self.prepare_canonical_read();
                if self.terminal.discipline.has_input() {
                    events |= POLLIN;
                }
            } else {
                let (minimum, interval) = self.settings.read_timing();
                let threshold = if interval == 0 { minimum.max(1) } else { 1 };
                if self.raw_ready.len() >= threshold {
                    events |= POLLIN;
                }
            }
        }
        // Any single byte other than a mapped newline fits in one slot.
        if self.pending_echo.is_empty() && self.output.len() < QUEUE_CAPACITY {
            events |= POLLOUT;
        }
        events
    }

    fn prepare_canonical_read(&mut self) {
        if !self.terminal.discipline.has_input() {
            self.input_paused = false;
            self.pump_input();
        }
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

    fn slave_written(&mut self, bytes: &[u8]) -> Option<FsResult<usize>> {
        if !self.master_open {
            return Some(Err(Errno::EIO));
        }
        if self.output_stopped || !self.pending_echo.is_empty() {
            return None;
        }
        let mut count = 0;
        let mut expanded = Vec::with_capacity(8);
        for &byte in bytes {
            expanded.clear();
            let mut next_col = self.output_col;
            self.settings
                .process_output_byte(byte, &mut next_col, &mut expanded);
            if self.output.len() + expanded.len() > QUEUE_CAPACITY {
                break;
            }
            self.output_col = next_col;
            self.output.extend(expanded.iter().copied());
            count += 1;
        }
        (count != 0).then_some(Ok(count))
    }
}

fn current_job() -> Option<Job> {
    #[cfg(not(host_model))]
    return crate::scheduler::current_job();
    #[cfg(host_model)]
    None
}

pub(crate) struct PtyMaster {
    pair: Arc<PtyPair>,
    stat: Stat,
}

impl PtyMaster {
    pub(crate) fn number(&self) -> u32 {
        self.pair.number
    }

    pub(crate) fn window(&self) -> FsResult<[u8; WINSIZE_SIZE]> {
        self.pair.window()
    }

    pub(crate) fn set_window(&self, window: [u8; WINSIZE_SIZE]) -> FsResult<()> {
        self.pair.set_window(window)
    }

    pub(crate) fn slave_locked(&self) -> bool {
        self.pair.state.lock().locked
    }

    pub(crate) fn lock_slave(&self, locked: bool) {
        self.pair.state.lock().locked = locked;
    }

    pub(crate) fn in_queue_bytes(&self) -> FsResult<i32> {
        let state = self.pair.state.lock();
        Ok(state.output.len().min(i32::MAX as usize) as i32)
    }

    pub(crate) fn out_queue_bytes(&self) -> FsResult<i32> {
        let state = self.pair.state.lock();
        Ok((state.input.len() + state.raw_ready.len()).min(i32::MAX as usize) as i32)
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
        // Publish SIGHUP before a slave reader can observe EOF and exit.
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

    fn supports_nonblocking(&self) -> bool {
        true
    }

    fn poll_events(&self) -> i16 {
        self.pair.state.lock().master_events()
    }

    fn read_stream(&self, buffer: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        PtyPair::transfer(nonblocking, || self.pair.state.lock().master_read(buffer))
    }

    fn write_stream(&self, bytes: &[u8], nonblocking: bool) -> FsResult<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        PtyPair::transfer(nonblocking, || {
            let mut signaled = None;
            let result = self.pair.state.lock().master_written(bytes, &mut signaled);
            // Queue signal before a reader can observe the cleared queues.
            #[cfg(not(host_model))]
            if let Some((job, sig)) = signaled {
                crate::scheduler::signal_group(job, sig);
            }
            result
        })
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

impl PtySlave {
    pub(crate) fn settings(&self) -> FsResult<[u8; TERMIOS_SIZE]> {
        let state = self.0.state.lock();
        state
            .master_open
            .then(|| state.settings.encode())
            .ok_or(Errno::EIO)
    }

    pub(crate) fn set_settings(&self, bytes: [u8; TERMIOS_SIZE], flush: bool) -> FsResult<()> {
        let settings = Settings::decode(bytes)?;
        let mut state = self.0.state.lock();
        if !state.master_open {
            return Err(Errno::EIO);
        }
        state.set_settings(settings, flush);
        drop(state);
        wake_io();
        Ok(())
    }

    pub(crate) fn number(&self) -> u32 {
        self.0.number
    }

    pub(crate) fn flush(&self, queue: u64) -> FsResult<()> {
        let mut state = self.0.state.lock();
        if !state.master_open {
            return Err(Errno::EIO);
        }
        match queue {
            crate::syscall::abi::TCIFLUSH => state.flush_input(),
            crate::syscall::abi::TCOFLUSH => state.output.clear(),
            crate::syscall::abi::TCIOFLUSH => {
                state.flush_input();
                state.output.clear();
            }
            _ => return Err(Errno::EINVAL),
        }
        drop(state);
        wake_io();
        Ok(())
    }

    pub(crate) fn window(&self) -> FsResult<[u8; WINSIZE_SIZE]> {
        self.0.window()
    }

    pub(crate) fn set_window(&self, window: [u8; WINSIZE_SIZE]) -> FsResult<()> {
        self.0.set_window(window)
    }

    pub(crate) fn flow_control(&self, action: u64) -> FsResult<()> {
        let mut state = self.0.state.lock();
        if !state.master_open {
            return Err(Errno::EIO);
        }
        match action {
            0 => state.output_stopped = true,  // TCOOFF
            1 => state.output_stopped = false, // TCOON
            2 | 3 => {}                        // TCIOFF / TCION
            _ => return Err(Errno::EINVAL),
        }
        state.pump_input();
        drop(state);
        wake_io();
        Ok(())
    }

    pub(crate) fn in_queue_bytes(&self) -> FsResult<i32> {
        let mut state = self.0.state.lock();
        if !state.master_open {
            return Err(Errno::EIO);
        }
        let n = if state.settings.canonical() {
            state.prepare_canonical_read();
            state.terminal.discipline.queued_bytes()
        } else {
            state.pump_input();
            state.raw_ready.len()
        };
        Ok(n.min(i32::MAX as usize) as i32)
    }

    pub(crate) fn out_queue_bytes(&self) -> FsResult<i32> {
        let state = self.0.state.lock();
        if !state.master_open {
            return Err(Errno::EIO);
        }
        Ok((state.output.len() + state.pending_echo.len()).min(i32::MAX as usize) as i32)
    }
}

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

    fn attach_controlling(&self, pid: ProcessId, job: Job) -> FsResult<()> {
        let tty = ControllingTty::Pty(Arc::downgrade(&self.0));
        self.with_terminal(|state| state.attach_with(pid, job, tty))
    }

    fn set_echo(&self, enabled: bool, flush: bool) -> FsResult<()> {
        let mut state = self.0.state.lock();
        if !state.master_open {
            return Err(Errno::EIO);
        }
        let settings = state.settings.with_echo(enabled);
        state.set_settings(settings, flush);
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

    fn supports_nonblocking(&self) -> bool {
        true
    }

    fn poll_events(&self) -> i16 {
        let job = current_job();
        let mut state = self.0.state.lock();
        let previous = state.input.len();
        let result = state.slave_events(job);
        if state.input.len() != previous {
            drop(state);
            wake_io();
        }
        result
    }

    fn read_stream(&self, buffer: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let job = current_job();
        let mut count = 0;
        let mut timer = None;
        let mut timing = None;
        let mut started = now();
        let finish = |count: usize| ControlFlow::Break(Ok(count));
        wait(|| {
            let mut state = self.0.state.lock();
            if !state.master_open {
                return finish(count);
            }
            if !state.terminal.permits_read(job) {
                if count != 0 {
                    return finish(count);
                }
                #[cfg(not(host_model))]
                if let Some(caller_job) = job
                    && state.terminal.is_background_same_session(job)
                {
                    drop(state);
                    let err = super::terminal::background_job_control(
                        caller_job,
                        crate::process::signals::SIGTTIN,
                    );
                    return ControlFlow::Break(Err(err));
                }
                return ControlFlow::Break(Err(Errno::EIO));
            }
            let interrupted = state.terminal.take_interrupted_read(job);
            #[cfg(not(host_model))]
            let canceled_prompt = interrupted && crate::scheduler::sigint_ignored();
            #[cfg(host_model)]
            let canceled_prompt = interrupted;
            if signal_pending() || canceled_prompt {
                return if count != 0 {
                    finish(count)
                } else {
                    ControlFlow::Break(Err(Errno::EINTR))
                };
            }
            if state.settings.canonical() {
                if count != 0 {
                    return finish(count);
                }
                let queued = state.input.len();
                state.prepare_canonical_read();
                let read = state.terminal.discipline.read(buffer);
                if read.is_some() || state.input.len() != queued {
                    drop(state);
                    wake_io();
                }
                return match read {
                    Some(read) => finish(read),
                    None if nonblocking => ControlFlow::Break(Err(Errno::EAGAIN)),
                    None => ControlFlow::Continue(None),
                };
            }
            let current = state.settings.read_timing();
            if timing != Some(current) {
                if count != 0 {
                    return finish(count);
                }
                if timing.is_some() {
                    started = now();
                }
                timer = Some(ReadTimer::new(started, buffer.len(), current));
                timing = Some(current);
            }
            let timer = timer.as_mut().expect("raw read has timer state");
            let before = count;
            while count < buffer.len() {
                if state.raw_ready.is_empty() && !state.input.is_empty() {
                    state.pump_input();
                }
                let Some(byte) = state.raw_ready.front() else {
                    break;
                };
                if !nonblocking && !timer.accepts(byte.arrived) {
                    break;
                }
                buffer[count] = byte.value;
                timer.received(byte.arrived);
                state.raw_ready.pop_front();
                count += 1;
            }
            if count != before {
                state.pump_input();
                drop(state);
                wake_io();
            }
            if nonblocking && count == 0 {
                ControlFlow::Break(Err(Errno::EAGAIN))
            } else if nonblocking || timer.complete(now(), count) {
                finish(count)
            } else {
                ControlFlow::Continue(timer.deadline)
            }
        })
    }

    fn write_stream(&self, bytes: &[u8], nonblocking: bool) -> FsResult<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        #[cfg(not(host_model))]
        {
            let job = current_job();
            let state = self.0.state.lock();
            if state.settings.tostop()
                && let Some(caller_job) = job
                && state.terminal.is_background_same_session(job)
            {
                drop(state);
                return Err(super::terminal::background_job_control(
                    caller_job,
                    crate::process::signals::SIGTTOU,
                ));
            }
        }
        PtyPair::transfer(nonblocking, || self.0.state.lock().slave_written(bytes))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
