//! Physical terminal endpoints, shared by devfs opens and the input drivers.

use super::pty::{ReadTimer, TermiosSettings};
use super::readiness::{POLLHUP, POLLIN, POLLOUT};
use super::terminal::{ControllingTty, Sessions, Terminal, TerminalLock, TerminalState};
use super::{Errno, FsResult, Inode, InodeKind, Stat};
use crate::fs::credentials::Permissions;
use crate::process::Job;
use crate::syscall::abi::{
    TCIFLUSH, TCIOFLUSH, TCOFLUSH, TERMIOS_SIZE, WINSIZE_SIZE, terminal_window_size,
};
use crate::task::ProcessId;
#[cfg(not(host_model))]
use crate::task::WaitQueue;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::ops::ControlFlow;
use core::sync::atomic::{AtomicU64, Ordering};

/// Number of local virtual terminals (`/dev/tty1`..`/dev/tty6`).
pub const NUM_VTS: usize = 6;

#[cfg(host_model)]
const RAW_CAPACITY: usize = 256;
#[cfg(not(host_model))]
const RAW_CAPACITY: usize = if cfg!(feature = "gpm") {
    crate::drivers::tty::LINE_MAX
} else {
    1024
};
const SIGNAL_CAPACITY: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Backend {
    Shared,
    Display(usize),
    Serial,
}

#[derive(Clone, Copy)]
struct InputByte {
    value: u8,
    arrived: u64,
}

#[derive(Clone)]
pub(super) struct PhysicalTtys {
    shared: Option<Arc<PhysicalTty>>,
    pub(super) displays: [Option<Arc<PhysicalTty>>; NUM_VTS],
    pub(super) serial: Option<Arc<PhysicalTty>>,
}

impl PhysicalTtys {
    pub(super) fn new(sessions: &Arc<Sessions>, shared: bool, display: bool, serial: bool) -> Self {
        let shared = shared || (!display && !serial);
        let displays = core::array::from_fn(|vt| {
            (!shared && display).then(|| PhysicalTty::new(Backend::Display(vt), sessions.clone()))
        });
        Self {
            shared: shared.then(|| PhysicalTty::new(Backend::Shared, sessions.clone())),
            displays,
            serial: (!shared && serial)
                .then(|| PhysicalTty::new(Backend::Serial, sessions.clone())),
        }
    }

    pub(super) fn console(&self) -> &Arc<PhysicalTty> {
        self.shared
            .as_ref()
            .or(self.serial.as_ref())
            .or(self.displays[0].as_ref())
            .expect("the system always has a console endpoint")
    }

    fn input(&self, backend: Backend) -> Option<&Arc<PhysicalTty>> {
        self.shared.as_ref().or(match backend {
            Backend::Display(idx) => {
                #[cfg(not(host_model))]
                {
                    let active = crate::drivers::seat::active_vt().min(NUM_VTS - 1);
                    let _ = idx;
                    self.displays[active].as_ref()
                }
                #[cfg(host_model)]
                self.displays.get(idx).and_then(|d| d.as_ref())
            }
            Backend::Serial => self.serial.as_ref(),
            Backend::Shared => None,
        })
    }

    #[cfg(not(host_model))]
    fn visible_display(&self) -> Option<&Arc<PhysicalTty>> {
        if let Some(shared) = &self.shared {
            return Some(shared);
        }
        let active = crate::drivers::seat::active_vt().min(NUM_VTS - 1);
        self.displays[active].as_ref()
    }

    #[cfg(not(host_model))]
    fn endpoints(&self) -> Vec<Arc<PhysicalTty>> {
        let mut out = Vec::with_capacity(NUM_VTS + 2);
        if let Some(s) = &self.shared {
            out.push(s.clone());
        }
        for d in self.displays.iter().flatten() {
            out.push(d.clone());
        }
        if let Some(s) = &self.serial {
            out.push(s.clone());
        }
        out
    }

    #[cfg(not(host_model))]
    pub(super) fn register(self) {
        *SYSTEM.lock() = Some(self);
    }
}

#[cfg(not(host_model))]
static SYSTEM: TerminalLock<Option<PhysicalTtys>> = TerminalLock::new(None);

#[cfg(not(host_model))]
static SIGNAL_WAIT: TerminalLock<WaitQueue> =
    TerminalLock::new(WaitQueue::new(crate::scheduler::CONSOLE_INTERRUPT_WAIT_ID));

#[derive(Clone, Copy, PartialEq, Eq)]
struct TerminalSignal {
    generation: u64,
    job: Job,
    signal: i32,
    echo_byte: u8,
    echo_ctl: bool,
    noflsh: bool,
}

fn now() -> u64 {
    #[cfg(not(host_model))]
    return crate::time::now_ns();
    #[cfg(host_model)]
    0
}

fn wake_io() {
    #[cfg(not(host_model))]
    crate::scheduler::wake_io();
}

fn initial_window(backend: Backend) -> [u8; WINSIZE_SIZE] {
    #[cfg(not(host_model))]
    if matches!(backend, Backend::Display(_) | Backend::Shared) {
        let (rows, cols, x_px, y_px) = crate::drivers::console::dimensions();
        let mut size = [0u8; WINSIZE_SIZE];
        size[0..2].copy_from_slice(&rows.to_le_bytes());
        size[2..4].copy_from_slice(&cols.to_le_bytes());
        size[4..6].copy_from_slice(&x_px.to_le_bytes());
        size[6..8].copy_from_slice(&y_px.to_le_bytes());
        return size;
    }
    #[cfg(host_model)]
    let _ = backend;
    terminal_window_size()
}

struct State {
    terminal: TerminalState,
    settings: TermiosSettings,
    window: [u8; WINSIZE_SIZE],
    generation: u64,
    raw: VecDeque<InputByte>,
    raw_ready: VecDeque<InputByte>,
    input_paused: bool,
    output_col: usize,
    output_stopped: bool,
    #[cfg(not(host_model))]
    #[cfg(feature = "gpm")]
    clipboard: Vec<u8>,
    signals: VecDeque<TerminalSignal>,
    #[cfg(host_model)]
    output: Vec<u8>,
}

impl State {
    fn flush_input(&mut self) {
        self.raw.clear();
        self.raw_ready.clear();
        self.input_paused = false;
        self.terminal.discipline.flush_input();
    }

    fn detach(&mut self) {
        self.terminal.detach();
        #[cfg(not(host_model))]
        #[cfg(feature = "gpm")]
        self.clipboard.clear();
        self.signals.clear();
        self.output_stopped = false;
        self.flush_input();
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn allows_mouse_paste(&self) -> bool {
        // Block paste only in canonical no-echo mode (e.g. password prompts);
        // non-canonical shells (Bash Readline, sh line editor) disable ECHO
        // because they echo input themselves.
        !self.settings.canonical() || self.settings.echo()
    }

    fn set_settings(&mut self, settings: TermiosSettings, flush: bool) {
        if flush {
            self.flush_input();
        } else if self.settings.canonical() != settings.canonical() {
            if settings.canonical() {
                self.terminal
                    .discipline
                    .queue_record(self.raw_ready.drain(..).map(|b| b.value).collect());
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
    }

    /// Push a single byte from IRQ/input context (zero allocation).
    /// Returns `true` if a job-control signal was queued for `signal_worker`.
    fn push_input(&mut self, byte: u8, arrived: u64) -> bool {
        let literal = self.settings.canonical() && self.terminal.discipline.is_literal_next();
        if !literal && self.settings.ixon() {
            if self.settings.is_stop(byte) {
                self.output_stopped = true;
                return false;
            }
            if self.settings.is_start(byte) {
                self.output_stopped = false;
                return false;
            }
            if self.output_stopped && self.settings.ixany() {
                self.output_stopped = false;
            }
        }
        if !literal
            && let Some(mapped) = self.settings.map_input(byte)
            && let Some(sig) = self.settings.signal_for(mapped)
            && let Some(job) = self.terminal.foreground
        {
            self.output_stopped = false;
            let noflsh = self.settings.noflsh();
            if !noflsh {
                self.raw.clear();
                self.raw_ready.clear();
            }
            let event = TerminalSignal {
                generation: self.generation,
                job,
                signal: sig,
                echo_byte: mapped,
                echo_ctl: self.settings.echoctl(),
                noflsh,
            };
            if self.signals.len() < SIGNAL_CAPACITY && !self.signals.contains(&event) {
                self.signals.push_back(event);
            }
            return true;
        }
        if self.raw.len() < RAW_CAPACITY {
            self.raw.push_back(InputByte {
                value: byte,
                arrived,
            });
        }
        false
    }

    /// Push a multi-byte escape sequence atomically (all-or-nothing) if >1 byte.
    fn push_input_slice(&mut self, bytes: &[u8], arrived: u64) -> bool {
        if bytes.len() == 1 {
            return self.push_input(bytes[0], arrived);
        }
        if bytes.is_empty() || bytes.len() > RAW_CAPACITY - self.raw.len() {
            return false;
        }
        let mut signaled = false;
        for &byte in bytes {
            signaled |= self.push_input(byte, arrived);
        }
        signaled
    }

    fn format_output(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        self.settings
            .process_output(bytes, &mut self.output_col, &mut out);
        out
    }

    fn pump_canonical(&mut self, echo_raw: &mut Vec<u8>) {
        if !self.terminal.discipline.has_input() {
            self.input_paused = false;
        }
        let settings = self.settings;
        while !self.input_paused && !self.terminal.discipline.has_input() {
            let Some(byte) = self.raw.pop_front() else {
                break;
            };
            if let Some(value) = settings.map_input(byte.value) {
                self.terminal
                    .discipline
                    .input_canonical(value, echo_raw, settings.editing());
                self.input_paused = self.terminal.discipline.has_input();
            }
        }
    }

    fn pump_raw(&mut self, echo_raw: &mut Vec<u8>) {
        let settings = self.settings;
        while self.raw_ready.len() < RAW_CAPACITY {
            let Some(byte) = self.raw.pop_front() else {
                break;
            };
            let Some(value) = settings.map_input(byte.value) else {
                continue;
            };
            self.raw_ready.push_back(InputByte { value, ..byte });
            if settings.echo() {
                echo_raw.push(value);
            }
        }
    }

    fn poll_events(&mut self, job: Option<Job>, echo_raw: &mut Vec<u8>) -> i16 {
        let mut events = 0;
        if self.terminal.permits_read(job) && self.signals.is_empty() {
            if self.settings.canonical() {
                self.pump_canonical(echo_raw);
                if self.terminal.discipline.has_input() {
                    events |= POLLIN;
                }
            } else {
                self.pump_raw(echo_raw);
                let (minimum, interval) = self.settings.read_timing();
                let threshold = if interval == 0 { minimum.max(1) } else { 1 };
                if self.raw_ready.len() >= threshold {
                    events |= POLLIN;
                }
            }
        }
        if !self.output_stopped {
            events |= POLLOUT;
        }
        events
    }
}

pub(super) struct PhysicalTty {
    backend: Backend,
    #[cfg(not(host_model))]
    vt: Option<TerminalLock<crate::drivers::vt::VtScreen>>,
    state: TerminalLock<State>,
}

impl PhysicalTty {
    fn new(backend: Backend, sessions: Arc<Sessions>) -> Arc<Self> {
        #[cfg(not(host_model))]
        let vt = matches!(backend, Backend::Display(_) | Backend::Shared).then(|| {
            let (rows, cols, _, _) = crate::drivers::console::dimensions();
            TerminalLock::new(crate::drivers::vt::VtScreen::new(
                usize::from(cols),
                usize::from(rows),
            ))
        });
        Arc::new(Self {
            backend,
            #[cfg(not(host_model))]
            vt,
            state: TerminalLock::new(State {
                terminal: TerminalState::new(sessions),
                settings: TermiosSettings::default_console(),
                window: initial_window(backend),
                generation: 0,
                raw: VecDeque::with_capacity(RAW_CAPACITY),
                raw_ready: VecDeque::with_capacity(RAW_CAPACITY),
                input_paused: false,
                output_col: 0,
                output_stopped: false,
                #[cfg(not(host_model))]
                #[cfg(feature = "gpm")]
                clipboard: Vec::new(),
                signals: VecDeque::with_capacity(SIGNAL_CAPACITY),
                #[cfg(host_model)]
                output: Vec::new(),
            }),
        })
    }

    pub(super) fn open_controlling(self: &Arc<Self>) -> Arc<dyn Inode> {
        let stat = Stat {
            ino: (1u64 << 33) + 7,
            fs_id: 0,
            kind: InodeKind::CharDevice,
            size: 0,
            nlink: 1,
            mtime_ns: 0,
            permissions: Permissions::root(0o666),
        };
        ConsoleFile::open(self, stat)
    }

    fn local_vt(&self) -> Option<usize> {
        match self.backend {
            Backend::Display(vt) => Some(vt),
            _ => None,
        }
    }

    pub(crate) fn device_id(&self) -> u32 {
        match self.backend {
            Backend::Shared => 0,
            Backend::Display(vt) => (vt + 1) as u32,
            Backend::Serial => 100,
        }
    }

    #[cfg(not(host_model))]
    fn notify_foreground(&self, foreground: Option<Job>) {
        if let Some(vt) = self.local_vt() {
            crate::drivers::seat::foreground_changed(vt, foreground);
        }
    }

    #[cfg(not(host_model))]
    fn is_visible(&self) -> bool {
        match self.backend {
            Backend::Shared => true,
            Backend::Display(vt) => crate::drivers::seat::visible(vt),
            Backend::Serial => false,
        }
    }

    /// Write raw bytes (already post-processed by `OPOST`) to the physical backend.
    #[cfg(not(host_model))]
    fn write_processed(&self, bytes: &[u8]) {
        use crate::drivers::console;
        if bytes.is_empty() {
            return;
        }
        let text = alloc::string::String::from_utf8_lossy(bytes);
        crate::klog::record(format_args!("{text}"));
        match self.backend {
            Backend::Shared => {
                console::write_serial(format_args!("{text}"));
                self.feed_vt(bytes);
            }
            Backend::Serial => console::write_serial(format_args!("{text}")),
            Backend::Display(_) => self.feed_vt(bytes),
        }
    }

    #[cfg(not(host_model))]
    fn feed_vt(&self, bytes: &[u8]) {
        let Some(vt_lock) = &self.vt else {
            return;
        };
        let responses = {
            let mut vt = vt_lock.lock();
            vt.write_bytes(bytes);
            let replies = vt.take_responses();
            if self.is_visible() {
                crate::drivers::console::render_vt(&mut vt);
            }
            replies
        };
        if !responses.is_empty() {
            let arrived = now();
            self.state.lock().push_input_slice(&responses, arrived);
            wake_io();
        }
    }

    fn write_echo_raw(&self, echo_raw: &[u8]) {
        if echo_raw.is_empty() {
            return;
        }
        let processed = self.state.lock().format_output(echo_raw);
        #[cfg(host_model)]
        self.state.lock().output.extend_from_slice(&processed);
        #[cfg(not(host_model))]
        self.write_processed(&processed);
    }
}

/// An open terminal handle belongs to the generation active when it opened.
pub struct ConsoleFile {
    tty: Arc<PhysicalTty>,
    // Accessed while holding the terminal state lock, including on renewal.
    generation: AtomicU64,
    stat: Stat,
}

impl ConsoleFile {
    #[cfg(not(host_model))]
    pub(crate) fn graphical(&self, caller: Job) -> FsResult<Arc<crate::drivers::seat::SeatFile>> {
        let vt = self.tty.local_vt().ok_or(Errno::ENOTTY)?;
        let state = self.tty.state.lock();
        self.check(&state)?;
        if state.terminal.foreground != Some(caller) {
            return Err(Errno::EACCES);
        }
        crate::drivers::seat::acquire(vt, caller, self.stat)
    }

    pub(super) fn open(tty: &Arc<PhysicalTty>, stat: Stat) -> Arc<dyn Inode> {
        Arc::new(Self {
            tty: tty.clone(),
            generation: AtomicU64::new(tty.state.lock().generation),
            stat,
        })
    }

    fn check(&self, state: &State) -> FsResult<()> {
        if self.generation.load(Ordering::Relaxed) != state.generation {
            return Err(Errno::EIO);
        }
        Ok(())
    }

    pub fn check_current(&self) -> FsResult<()> {
        self.check(&self.tty.state.lock())
    }

    pub(crate) fn tty_device_id(&self) -> FsResult<u32> {
        self.check_current()?;
        Ok(self.tty.device_id())
    }

    /// Retire the terminal's old handles and bind this file to the new
    /// generation. The syscall restricts this operation to root PID 1.
    pub fn renew(&self) -> FsResult<()> {
        let mut state = self.tty.state.lock();
        self.check(&state)?;
        state.generation = state.generation.checked_add(1).ok_or(Errno::EIO)?;
        state.detach();
        #[cfg(not(host_model))]
        self.tty.notify_foreground(None);
        state.settings = TermiosSettings::default_console();
        state.window = initial_window(self.tty.backend);
        state.terminal.discipline.set_echo(true);
        self.generation.store(state.generation, Ordering::Relaxed);
        drop(state);
        wake_io();
        Ok(())
    }

    pub(crate) fn settings(&self) -> FsResult<[u8; TERMIOS_SIZE]> {
        let state = self.tty.state.lock();
        self.check(&state)?;
        Ok(state.settings.encode())
    }

    pub(crate) fn set_settings(&self, bytes: [u8; TERMIOS_SIZE], flush: bool) -> FsResult<()> {
        let settings = TermiosSettings::decode(bytes)?;
        let mut state = self.tty.state.lock();
        self.check(&state)?;
        state.set_settings(settings, flush);
        drop(state);
        wake_io();
        Ok(())
    }

    pub(crate) fn flush(&self, queue: u64) -> FsResult<()> {
        let mut state = self.tty.state.lock();
        self.check(&state)?;
        match queue {
            TCIFLUSH | TCIOFLUSH => state.flush_input(),
            TCOFLUSH => {}
            _ => return Err(Errno::EINVAL),
        }
        drop(state);
        wake_io();
        Ok(())
    }

    pub(crate) fn flow_control(&self, action: u64) -> FsResult<()> {
        let mut state = self.tty.state.lock();
        self.check(&state)?;
        match action {
            0 => state.output_stopped = true,  // TCOOFF
            1 => state.output_stopped = false, // TCOON
            2 | 3 => {}                        // TCIOFF / TCION
            _ => return Err(Errno::EINVAL),
        }
        drop(state);
        wake_io();
        Ok(())
    }

    pub(crate) fn in_queue_bytes(&self) -> FsResult<i32> {
        let mut echo_raw = Vec::new();
        let n = {
            let mut state = self.tty.state.lock();
            self.check(&state)?;
            if state.settings.canonical() {
                state.pump_canonical(&mut echo_raw);
                state.terminal.discipline.queued_bytes()
            } else {
                state.pump_raw(&mut echo_raw);
                state.raw_ready.len()
            }
        };
        self.tty.write_echo_raw(&echo_raw);
        Ok(n.min(i32::MAX as usize) as i32)
    }

    pub(crate) fn out_queue_bytes(&self) -> FsResult<i32> {
        self.check_current()?;
        Ok(0)
    }

    pub(crate) fn window(&self) -> FsResult<[u8; WINSIZE_SIZE]> {
        let state = self.tty.state.lock();
        self.check(&state)?;
        Ok(state.window)
    }

    pub(crate) fn set_window(&self, window: [u8; WINSIZE_SIZE]) -> FsResult<()> {
        let foreground = {
            let mut state = self.tty.state.lock();
            self.check(&state)?;
            if state.window == window {
                return Ok(());
            }
            state.window = window;
            state.terminal.foreground
        };
        #[cfg(not(host_model))]
        if let Some(job) = foreground {
            crate::scheduler::resize_group(job);
        }
        #[cfg(host_model)]
        let _ = foreground;
        Ok(())
    }

    #[cfg(host_model)]
    pub fn feed_input(&self, bytes: &[u8]) {
        for &byte in bytes {
            self.tty.state.lock().push_input(byte, 0);
        }
    }

    #[cfg(host_model)]
    pub fn take_output(&self) -> Vec<u8> {
        core::mem::take(&mut self.tty.state.lock().output)
    }

    fn read_as(
        &self,
        buffer: &mut [u8],
        nonblocking: bool,
        current_job: impl Fn() -> Option<Job>,
    ) -> FsResult<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let mut count = 0usize;
        let mut timer: Option<ReadTimer> = None;
        let mut timing: Option<(usize, u64)> = None;
        let mut started = now();

        #[cfg_attr(not(host_model), allow(unused_mut))]
        fn wait_read(
            nonblocking: bool,
            mut step: impl FnMut() -> ControlFlow<FsResult<usize>, Option<u64>>,
        ) -> FsResult<usize> {
            #[cfg(not(host_model))]
            {
                let _ = nonblocking;
                crate::scheduler::wait_io(step)
            }
            #[cfg(host_model)]
            match step() {
                ControlFlow::Break(result) => result,
                ControlFlow::Continue(_) => {
                    if nonblocking {
                        Err(Errno::EAGAIN)
                    } else {
                        Ok(0)
                    }
                }
            }
        }

        wait_read(nonblocking, || {
            let mut echo_raw = Vec::new();
            let outcome = {
                let mut state = self.tty.state.lock();
                if let Err(err) = self.check(&state) {
                    return ControlFlow::Break(Err(err));
                }
                let job = current_job();
                if !state.terminal.permits_read(job) {
                    if count != 0 {
                        return ControlFlow::Break(Ok(count));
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
                let sig_pending = crate::scheduler::signal_pending();
                #[cfg(host_model)]
                let sig_pending = false;
                if sig_pending || interrupted {
                    return if count != 0 {
                        ControlFlow::Break(Ok(count))
                    } else {
                        ControlFlow::Break(Err(Errno::EINTR))
                    };
                }
                if !state.signals.is_empty() {
                    ControlFlow::Continue(None)
                } else if state.settings.canonical() {
                    if count != 0 {
                        ControlFlow::Break(Ok(count))
                    } else {
                        state.pump_canonical(&mut echo_raw);
                        match state.terminal.discipline.read(buffer) {
                            Some(n) => ControlFlow::Break(Ok(n)),
                            None if nonblocking => ControlFlow::Break(Err(Errno::EAGAIN)),
                            None => ControlFlow::Continue(None),
                        }
                    }
                } else {
                    let current = state.settings.read_timing();
                    if timing != Some(current) {
                        if count != 0 {
                            return ControlFlow::Break(Ok(count));
                        }
                        if timing.is_some() {
                            started = now();
                        }
                        timer = Some(ReadTimer::new(started, buffer.len(), current));
                        timing = Some(current);
                    }
                    let timer = timer.as_mut().expect("raw read has timer state");
                    while count < buffer.len() {
                        if state.raw_ready.is_empty() && !state.raw.is_empty() {
                            state.pump_raw(&mut echo_raw);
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
                    if nonblocking && count == 0 {
                        ControlFlow::Break(Err(Errno::EAGAIN))
                    } else if nonblocking || timer.complete(now(), count) {
                        ControlFlow::Break(Ok(count))
                    } else {
                        ControlFlow::Continue(timer.deadline)
                    }
                }
            };
            self.tty.write_echo_raw(&echo_raw);
            outcome
        })
    }

    fn write_bytes(&self, bytes: &[u8], nonblocking: bool) -> FsResult<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        #[cfg(not(host_model))]
        {
            let job = crate::scheduler::current_job();
            let state = self.tty.state.lock();
            self.check(&state)?;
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
            drop(state);
            // Wait if XOFF paused output.
            crate::scheduler::wait_io(|| {
                let state = self.tty.state.lock();
                if let Err(err) = self.check(&state) {
                    return ControlFlow::Break(Err(err));
                }
                if !state.output_stopped {
                    ControlFlow::Break(Ok(()))
                } else if nonblocking {
                    ControlFlow::Break(Err(Errno::EAGAIN))
                } else if crate::scheduler::signal_pending() {
                    ControlFlow::Break(Err(Errno::EINTR))
                } else {
                    ControlFlow::Continue(None)
                }
            })?;
        }
        #[cfg(host_model)]
        let _ = nonblocking;

        let processed = {
            let mut state = self.tty.state.lock();
            self.check(&state)?;
            state.format_output(bytes)
        };
        #[cfg(host_model)]
        {
            self.tty.state.lock().output.extend_from_slice(&processed);
        }
        #[cfg(not(host_model))]
        {
            self.tty.write_processed(&processed);
        }
        Ok(bytes.len())
    }
}

impl Terminal for ConsoleFile {
    fn with_terminal<T>(
        &self,
        operation: impl FnOnce(&mut TerminalState) -> FsResult<T>,
    ) -> FsResult<T> {
        let mut state = self.tty.state.lock();
        self.check(&state)?;
        #[cfg(not(host_model))]
        let previous = state.terminal.foreground;
        let result = operation(&mut state.terminal);
        #[cfg(not(host_model))]
        if state.terminal.foreground != previous {
            self.tty.notify_foreground(state.terminal.foreground);
            drop(state);
            use core::sync::atomic::AtomicBool;
            static WORKER_STARTED: AtomicBool = AtomicBool::new(false);
            if !WORKER_STARTED.swap(true, Ordering::Relaxed) {
                crate::scheduler::spawn_kernel_task(signal_worker, "terminal-signal");
            }
            wake_io();
        }
        result
    }

    fn attach_controlling(&self, pid: ProcessId, job: Job) -> FsResult<()> {
        let tty = ControllingTty::Physical(Arc::downgrade(&self.tty));
        self.with_terminal(|state| state.attach_with(pid, job, tty))
    }

    fn set_echo(&self, enabled: bool, flush: bool) -> FsResult<()> {
        let mut state = self.tty.state.lock();
        self.check(&state)?;
        if flush {
            state.flush_input();
        }
        state.settings = state.settings.with_echo(enabled);
        state.terminal.discipline.set_echo(enabled);
        drop(state);
        wake_io();
        Ok(())
    }
}

impl Inode for ConsoleFile {
    fn stat(&self) -> Stat {
        self.stat
    }

    fn is_terminal(&self) -> bool {
        true
    }

    fn is_stream(&self) -> bool {
        true
    }

    fn supports_nonblocking(&self) -> bool {
        true
    }

    fn poll_events(&self) -> i16 {
        #[cfg(not(host_model))]
        let job = crate::scheduler::current_job();
        #[cfg(host_model)]
        let job = None;
        let mut echo_raw = Vec::new();
        let events = {
            let mut state = self.tty.state.lock();
            if self.check(&state).is_err() {
                return POLLHUP;
            }
            state.poll_events(job, &mut echo_raw)
        };
        self.tty.write_echo_raw(&echo_raw);
        events
    }

    fn read_stream(&self, buffer: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        #[cfg(not(host_model))]
        let current_job = crate::scheduler::current_job;
        #[cfg(host_model)]
        let current_job = || None;
        self.read_as(buffer, nonblocking, current_job)
    }

    fn write_stream(&self, bytes: &[u8], nonblocking: bool) -> FsResult<usize> {
        self.write_bytes(bytes, nonblocking)
    }

    fn read_at(&self, _offset: u64, buffer: &mut [u8]) -> FsResult<usize> {
        self.read_stream(buffer, false)
    }

    fn write_at(&self, _offset: u64, bytes: &[u8]) -> FsResult<usize> {
        self.write_stream(bytes, false)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Route a single byte from a physical input source. Safe in an interrupt handler.
#[cfg(not(host_model))]
pub(crate) fn push_input(backend: Backend, byte: u8) {
    push_input_slice(backend, &[byte]);
}

/// Route a slice of bytes (e.g. a multi-byte escape sequence) atomically. Safe in an IRQ handler.
#[cfg(not(host_model))]
pub(crate) fn push_input_slice(backend: Backend, bytes: &[u8]) {
    let tty = SYSTEM
        .lock()
        .as_ref()
        .and_then(|ttys| ttys.input(backend))
        .cloned();
    if let Some(tty) = tty {
        // Snap active VT scrollback to bottom on keypress.
        if matches!(backend, Backend::Display(_))
            && let Some(vt_lock) = &tty.vt
            && let Some(mut vt) = vt_lock.try_lock()
            && vt.snap_to_bottom()
            && tty.is_visible()
        {
            crate::drivers::console::render_vt(&mut vt);
        }
        let signaled = tty.state.lock().push_input_slice(bytes, now());
        if signaled {
            crate::scheduler::wake_one(&SIGNAL_WAIT);
        } else {
            wake_io();
        }
    }
}

/// Query active VT's keyboard input modes (`DECCKM`, `DECKPAM`). IRQ-safe.
#[cfg(not(host_model))]
pub(crate) fn active_vt_key_modes() -> crate::drivers::keymap::KeyModes {
    let tty = SYSTEM
        .lock()
        .as_ref()
        .and_then(|ttys| ttys.visible_display())
        .cloned();
    if let Some(tty) = tty
        && let Some(vt_lock) = &tty.vt
        && let Some(vt) = vt_lock.try_lock()
    {
        return crate::drivers::keymap::KeyModes {
            app_cursor: vt.app_cursor_keys(),
            app_keypad: vt.app_keypad(),
        };
    }
    crate::drivers::keymap::KeyModes::default()
}

/// Scroll the active local VT's scrollback buffer (`delta > 0` scrolls up).
#[cfg(not(host_model))]
pub(crate) fn scroll_active_vt(delta: isize) {
    let tty = SYSTEM
        .lock()
        .as_ref()
        .and_then(|ttys| ttys.visible_display())
        .cloned();
    if let Some(tty) = tty
        && let Some(vt_lock) = &tty.vt
        && let Some(mut vt) = vt_lock.try_lock()
        && vt.scroll_view(delta)
        && tty.is_visible()
    {
        crate::drivers::console::render_vt(&mut vt);
    }
}

/// Clear the visible VT's screen grid when `/dev/fb0` releases the display.
#[cfg(not(host_model))]
pub(crate) fn clear_visible_vt() {
    let tty = SYSTEM
        .lock()
        .as_ref()
        .and_then(|ttys| ttys.visible_display())
        .cloned();
    if let Some(tty) = tty
        && let Some(vt_lock) = &tty.vt
    {
        let mut vt = vt_lock.lock();
        vt.clear_screen();
        vt.clear_dirty();
    }
}

/// Update the local clipboard and queue a complete paste as terminal input.
#[cfg(not(host_model))]
#[cfg(feature = "gpm")]
pub(crate) fn mouse_input(update: impl FnOnce(&mut Vec<u8>) -> bool) {
    let tty = SYSTEM
        .lock()
        .as_ref()
        .and_then(|ttys| ttys.input(Backend::Display(0)))
        .cloned();
    if let Some(tty) = tty {
        let mut state = tty.state.lock();
        let allow_paste = state.allows_mouse_paste();
        let State { clipboard, raw, .. } = &mut *state;
        if update(clipboard)
            && allow_paste
            && !clipboard.is_empty()
            && clipboard.len() <= RAW_CAPACITY - raw.len()
        {
            let arrived = now();
            for &value in clipboard.iter() {
                raw.push_back(InputByte { value, arrived });
            }
            drop(state);
            wake_io();
        }
    }
}

#[cfg(not(host_model))]
pub(crate) fn wake_readers() {
    wake_io();
}

#[cfg(not(host_model))]
pub(crate) fn detach_session(session: ProcessId) {
    let Some(ttys) = SYSTEM.lock().clone() else {
        return;
    };
    for tty in ttys.endpoints() {
        let mut state = tty.state.lock();
        if state
            .terminal
            .foreground
            .is_some_and(|job| job.session == session)
        {
            state.detach();
            tty.notify_foreground(None);
            drop(state);
            wake_io();
        }
    }
}

#[cfg(not(host_model))]
#[cfg(any(feature = "kernel-shell", feature = "boot-test"))]
fn system_console() -> Arc<PhysicalTty> {
    SYSTEM
        .lock()
        .as_ref()
        .expect("devfs has a console")
        .console()
        .clone()
}

#[cfg(not(host_model))]
#[cfg(feature = "kernel-shell")]
pub(crate) fn read_kernel_console() -> char {
    let tty = system_console();
    let byte = crate::scheduler::wait_io(|| match tty.state.lock().raw.pop_front() {
        Some(byte) => ControlFlow::Break(byte.value),
        None => ControlFlow::Continue(None),
    });
    char::from(byte)
}

#[cfg(not(host_model))]
#[cfg(feature = "boot-test")]
pub(crate) fn input_lock_masks_interrupts() -> bool {
    let tty = system_console();
    let _state = tty.state.lock();
    !crate::arch::x86_64::cpu::interrupts_enabled()
}

#[cfg(not(host_model))]
fn signal_worker() -> ! {
    let ttys = SYSTEM.lock().clone().expect("devfs has physical terminals");
    let endpoints = ttys.endpoints();
    loop {
        crate::scheduler::wait_event(&SIGNAL_WAIT, || {
            endpoints
                .iter()
                .any(|tty| !tty.state.lock().signals.is_empty())
        });
        for tty in &endpoints {
            let (event, echo) = {
                let state = tty.state.lock();
                (state.signals.front().copied(), state.terminal.echo())
            };
            let Some(event) = event else { continue };
            // Keep readers asleep until the signal echo is written.
            if echo {
                let echo_bytes: [u8; 3] = if event.echo_ctl && event.echo_byte < 32 {
                    [b'^', event.echo_byte + 64, b'\n']
                } else if event.echo_ctl && event.echo_byte == 127 {
                    *b"^?\n"
                } else {
                    [event.echo_byte, b'\n', 0]
                };
                let slice = if echo_bytes[2] == 0 {
                    &echo_bytes[..2]
                } else {
                    &echo_bytes[..3]
                };
                tty.write_echo_raw(slice);
            }
            let mut state = tty.state.lock();
            if state.signals.front() != Some(&event) {
                continue;
            }
            state.signals.pop_front();
            if state.generation == event.generation
                && state
                    .terminal
                    .foreground
                    .is_some_and(|job| job.session == event.job.session)
            {
                if !event.noflsh {
                    state.terminal.interrupt(event.job);
                }
                // Serialize signal delivery against renewal of this terminal.
                crate::scheduler::signal_group(event.job, event.signal);
            }
            drop(state);
            wake_io();
        }
    }
}

#[cfg(not(host_model))]
pub(crate) fn local_vts() -> bool {
    SYSTEM
        .lock()
        .as_ref()
        .is_some_and(|ttys| ttys.displays[1].is_some())
}

#[cfg(not(host_model))]
pub(crate) fn redraw_vt(vt_idx: usize) {
    let tty = SYSTEM
        .lock()
        .as_ref()
        .and_then(|ttys| ttys.displays.get(vt_idx).and_then(|d| d.clone()));
    if let Some(tty) = tty
        && let Some(vt_lock) = &tty.vt
    {
        let mut vt = vt_lock.lock();
        vt.mark_all_dirty();
        crate::drivers::console::render_vt(&mut vt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::credentials::Credentials;
    use crate::fs::devfs::DevFs;
    use crate::fs::{FileSystem, OpenFlags};
    use crate::task::ProcessId;

    #[test]
    fn console_reads_require_current_foreground_membership() {
        let devices = DevFs::new();
        let node = devices.root().lookup("console").unwrap();
        let inode = node
            .open(OpenFlags::READ_WRITE, &Credentials::ROOT)
            .unwrap()
            .unwrap();
        let console = inode.as_any().downcast_ref::<ConsoleFile>().unwrap();
        let shell = Job {
            session: ProcessId(2),
            group: ProcessId(2),
        };
        let command = Job {
            session: shell.session,
            group: ProcessId(3),
        };
        console.attach_controlling(shell.group, shell).unwrap();
        console
            .with_terminal(|state| state.set_foreground(shell, command.group, |job| job == command))
            .unwrap();
        console.feed_input(b"hello\n");
        let mut buffer = [0; 16];
        assert_eq!(
            console.read_as(&mut buffer, false, || Some(shell)),
            Err(Errno::EIO)
        );
        assert_eq!(console.read_as(&mut buffer, false, || Some(command)), Ok(6));
        assert_eq!(&buffer[..6], b"hello\n");
    }

    fn file(devices: &DevFs, name: &str) -> Arc<dyn Inode> {
        devices
            .root()
            .lookup(name)
            .unwrap()
            .open(OpenFlags::READ_WRITE, &Credentials::ROOT)
            .unwrap()
            .unwrap()
    }

    fn as_console(file: &Arc<dyn Inode>) -> &ConsoleFile {
        file.as_any().downcast_ref().unwrap()
    }

    #[test]
    fn input_sources_follow_split_or_shared_routing() {
        for shared in [false, true] {
            let ttys = PhysicalTtys::new(&Arc::new(Sessions::new()), shared, true, true);
            let keyboard = ttys.input(Backend::Display(0)).unwrap();
            let serial = ttys.input(Backend::Serial).unwrap();
            keyboard.state.lock().push_input(b'k', 0);
            serial.state.lock().push_input(b's', 0);
            assert!(Arc::ptr_eq(serial, ttys.console()));
            assert_eq!(
                keyboard.state.lock().raw.pop_front().map(|b| b.value),
                Some(b'k')
            );
            assert_eq!(
                serial.state.lock().raw.pop_front().map(|b| b.value),
                Some(b's')
            );
            assert!(keyboard.state.lock().raw.is_empty());
            assert_eq!(Arc::ptr_eq(keyboard, serial), shared);
        }
        let ttys = PhysicalTtys::new(&Arc::new(Sessions::new()), false, true, false);
        assert!(ttys.input(Backend::Serial).is_none());
        assert!(Arc::ptr_eq(
            ttys.input(Backend::Display(0)).unwrap(),
            ttys.console()
        ));
        assert!(ttys.input(Backend::Shared).is_none());
    }

    #[test]
    fn split_terminals_isolate_echo_foreground_flush_and_renewal() {
        let devices = DevFs::with_terminals(false, true, true);
        let display = file(&devices, "tty1");
        let serial = file(&devices, "ttyS0");
        let alias = file(&devices, "console");
        let screen = as_console(&display);
        let port = as_console(&serial);
        let system_console = as_console(&alias);
        let screen_job = Job {
            session: ProcessId(2),
            group: ProcessId(2),
        };
        let port_job = Job {
            session: ProcessId(3),
            group: ProcessId(3),
        };

        screen
            .attach_controlling(screen_job.session, screen_job)
            .unwrap();
        port.attach_controlling(port_job.session, port_job).unwrap();
        screen.feed_input(b"stale\n");
        port.feed_input(b"serial\n");
        screen.set_echo(false, true).unwrap();
        screen.feed_input(b"secret\n");
        let mut buffer = [0; 32];
        assert_eq!(
            screen.read_as(&mut buffer, false, || Some(port_job)),
            Err(Errno::EIO)
        );
        assert_eq!(
            screen.read_as(&mut buffer, false, || Some(screen_job)),
            Ok(7)
        );
        assert_eq!(&buffer[..7], b"secret\n");
        assert!(screen.take_output().is_empty());
        assert_eq!(
            system_console.read_as(&mut buffer, false, || Some(port_job)),
            Ok(7)
        );
        assert_eq!(&buffer[..7], b"serial\n");
        assert_eq!(port.take_output(), b"serial\r\n");

        screen.feed_input(b"partial\x03");
        assert_eq!(screen.tty.state.lock().signals[0].job, screen_job);
        assert!(port.tty.state.lock().signals.is_empty());
        assert_eq!(
            port.with_terminal(|tty| tty.foreground(port_job)),
            Ok(port_job.group)
        );

        let fresh = file(&devices, "ttyS0");
        as_console(&fresh).renew().unwrap();
        assert_eq!(port.check_current(), Err(Errno::EIO));
        assert_eq!(system_console.check_current(), Err(Errno::EIO));
        assert_eq!(screen.check_current(), Ok(()));
        assert_eq!(screen.echo(), Ok(false));
        assert_eq!(screen.tty.state.lock().signals[0].job, screen_job);
        assert_eq!(
            screen.with_terminal(|tty| tty.foreground(screen_job)),
            Ok(screen_job.group)
        );
    }

    #[test]
    fn mouse_paste_blocked_only_in_canonical_no_echo_mode() {
        let devices = DevFs::with_terminals(false, true, false);
        let display = file(&devices, "tty1");
        let screen = as_console(&display);

        // Default canonical + echo on: paste allowed.
        assert!(screen.tty.state.lock().allows_mouse_paste());

        // Canonical + echo off (password prompt): paste blocked.
        screen.set_echo(false, false).unwrap();
        assert!(!screen.tty.state.lock().allows_mouse_paste());

        // Non-canonical + echo off (Readline / sh line editor): paste allowed.
        let mut raw_no_echo = screen.settings().unwrap();
        // Clear ICANON (0o2) and ECHO (0o10) in c_lflag (bytes 12..16).
        let lflag = u32::from_le_bytes(raw_no_echo[12..16].try_into().unwrap());
        raw_no_echo[12..16].copy_from_slice(&(lflag & !(0o2 | 0o10)).to_le_bytes());
        screen.set_settings(raw_no_echo, false).unwrap();
        assert!(screen.tty.state.lock().allows_mouse_paste());

        // Non-canonical + echo on: paste allowed.
        screen.set_echo(true, false).unwrap();
        assert!(screen.tty.state.lock().allows_mouse_paste());
    }
}
