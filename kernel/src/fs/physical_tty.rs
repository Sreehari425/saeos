//! Physical terminal endpoints, shared by devfs opens and the input drivers.

use super::pty::TermiosSettings;
use super::terminal::{Sessions, Terminal, TerminalLock, TerminalState};
use super::{Errno, FsResult, Inode, Stat};
use crate::process::Job;
use crate::syscall::abi::{
    TCIFLUSH, TCIOFLUSH, TCOFLUSH, TERMIOS_SIZE, WINSIZE_SIZE, terminal_window_size,
};
#[cfg(not(host_model))]
use crate::task::{ProcessId, WaitQueue};
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(host_model)]
const RAW_CAPACITY: usize = 256;
#[cfg(not(host_model))]
const RAW_CAPACITY: usize = if cfg!(feature = "gpm") {
    crate::drivers::tty::LINE_MAX
} else {
    256
};
const INTERRUPT_CAPACITY: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Backend {
    Shared,
    Display,
    Display2,
    Serial,
}

#[derive(Clone)]
pub(super) struct PhysicalTtys {
    shared: Option<Arc<PhysicalTty>>,
    pub(super) display: Option<Arc<PhysicalTty>>,
    pub(super) display2: Option<Arc<PhysicalTty>>,
    pub(super) serial: Option<Arc<PhysicalTty>>,
}

impl PhysicalTtys {
    pub(super) fn new(sessions: &Arc<Sessions>, shared: bool, display: bool, serial: bool) -> Self {
        let shared = shared || (!display && !serial);
        Self {
            shared: shared.then(|| PhysicalTty::new(Backend::Shared, sessions.clone())),
            display: (!shared && display)
                .then(|| PhysicalTty::new(Backend::Display, sessions.clone())),
            display2: (!shared && display)
                .then(|| PhysicalTty::new(Backend::Display2, sessions.clone())),
            serial: (!shared && serial)
                .then(|| PhysicalTty::new(Backend::Serial, sessions.clone())),
        }
    }

    pub(super) fn console(&self) -> &Arc<PhysicalTty> {
        self.shared
            .as_ref()
            .or(self.serial.as_ref())
            .or(self.display.as_ref())
            .expect("the system always has a console endpoint")
    }

    fn input(&self, backend: Backend) -> Option<&Arc<PhysicalTty>> {
        self.shared.as_ref().or(match backend {
            Backend::Display => {
                #[cfg(not(host_model))]
                if !crate::drivers::seat::visible(0) {
                    return self.display2.as_ref();
                }
                self.display.as_ref()
            }
            Backend::Display2 => self.display2.as_ref(),
            Backend::Serial => self.serial.as_ref(),
            Backend::Shared => None,
        })
    }

    #[cfg(not(host_model))]
    fn endpoints(&self) -> impl Iterator<Item = &Arc<PhysicalTty>> {
        [&self.shared, &self.display, &self.display2, &self.serial]
            .into_iter()
            .flatten()
    }

    #[cfg(not(host_model))]
    pub(super) fn register(self) {
        *SYSTEM.lock() = Some(self);
    }
}

#[cfg(not(host_model))]
static SYSTEM: TerminalLock<Option<PhysicalTtys>> = TerminalLock::new(None);

#[cfg(not(host_model))]
static READ_WAIT: [TerminalLock<WaitQueue>; 4] = [
    TerminalLock::new(WaitQueue::new(crate::scheduler::CONSOLE_READ_WAIT_ID)),
    TerminalLock::new(WaitQueue::new(crate::scheduler::DISPLAY_READ_WAIT_ID)),
    TerminalLock::new(WaitQueue::new(crate::scheduler::SERIAL_READ_WAIT_ID)),
    TerminalLock::new(WaitQueue::new(
        crate::scheduler::SECOND_DISPLAY_READ_WAIT_ID,
    )),
];

#[cfg(not(host_model))]
static INTERRUPT_WAIT: TerminalLock<WaitQueue> =
    TerminalLock::new(WaitQueue::new(crate::scheduler::CONSOLE_INTERRUPT_WAIT_ID));

#[derive(Clone, Copy, PartialEq, Eq)]
struct Interrupt {
    generation: u64,
    job: Job,
}

struct State {
    terminal: TerminalState,
    settings: TermiosSettings,
    window: [u8; WINSIZE_SIZE],
    generation: u64,
    raw: VecDeque<u8>,
    #[cfg(not(host_model))]
    #[cfg(feature = "gpm")]
    clipboard: Vec<u8>,
    interrupts: VecDeque<Interrupt>,
    #[cfg(host_model)]
    output: Vec<u8>,
}

impl State {
    fn flush_input(&mut self) {
        self.raw.clear();
        self.terminal.discipline.flush_input();
    }

    fn detach(&mut self) {
        self.terminal.detach();
        #[cfg(not(host_model))]
        #[cfg(feature = "gpm")]
        self.clipboard.clear();
        self.interrupts.clear();
        self.flush_input();
    }

    /// Both queues are allocated at construction and bounded here, so an
    /// interrupt handler never allocates memory.
    fn push_input(&mut self, byte: u8) -> bool {
        if let Some(job) = self
            .terminal
            .foreground
            .filter(|_| self.settings.interrupts(byte))
        {
            self.raw.clear();
            let interrupt = Interrupt {
                generation: self.generation,
                job,
            };
            if self.interrupts.len() < INTERRUPT_CAPACITY && !self.interrupts.contains(&interrupt) {
                self.interrupts.push_back(interrupt);
            }
            true
        } else {
            if self.raw.len() < RAW_CAPACITY {
                self.raw.push_back(byte);
            }
            false
        }
    }
}

pub(super) struct PhysicalTty {
    #[cfg(not(host_model))]
    backend: Backend,
    #[cfg(not(host_model))]
    transcript: TerminalLock<VecDeque<u8>>,
    state: TerminalLock<State>,
}

impl PhysicalTty {
    fn new(backend: Backend, sessions: Arc<Sessions>) -> Arc<Self> {
        #[cfg(host_model)]
        let _ = backend;
        Arc::new(Self {
            #[cfg(not(host_model))]
            backend,
            #[cfg(not(host_model))]
            transcript: TerminalLock::new(VecDeque::new()),
            state: TerminalLock::new(State {
                terminal: TerminalState::new(sessions),
                settings: TermiosSettings::default_console(),
                window: terminal_window_size(),
                generation: 0,
                raw: VecDeque::with_capacity(RAW_CAPACITY),
                #[cfg(not(host_model))]
                #[cfg(feature = "gpm")]
                clipboard: Vec::new(),
                interrupts: VecDeque::with_capacity(INTERRUPT_CAPACITY),
                #[cfg(host_model)]
                output: Vec::new(),
            }),
        })
    }

    #[cfg(not(host_model))]
    fn local_vt(&self) -> Option<usize> {
        match self.backend {
            Backend::Display => Some(0),
            Backend::Display2 => Some(1),
            _ => None,
        }
    }

    // Call with the terminal state locked so acquire and revocation agree
    // on the foreground job and cannot publish transitions out of order.
    #[cfg(not(host_model))]
    fn notify_foreground(&self, foreground: Option<Job>) {
        if let Some(vt) = self.local_vt() {
            crate::drivers::seat::foreground_changed(vt, foreground);
        }
    }

    #[cfg(not(host_model))]
    fn read_wait(&self) -> &'static TerminalLock<WaitQueue> {
        &READ_WAIT[match self.backend {
            Backend::Shared => 0,
            Backend::Display => 1,
            Backend::Display2 => 3,
            Backend::Serial => 2,
        }]
    }

    #[cfg(not(host_model))]
    fn write_output(&self, bytes: &[u8]) {
        use crate::drivers::console;
        if bytes.is_empty() {
            return;
        }
        let output = alloc::string::String::from_utf8_lossy(bytes);
        crate::klog::record(format_args!("{output}"));
        match self.backend {
            Backend::Shared => {
                console::write_display(format_args!("{output}"));
                console::write_serial(format_args!("{output}"));
            }
            Backend::Serial => console::write_serial(format_args!("{output}")),
            Backend::Display | Backend::Display2 => {
                const HISTORY: usize = 32 * 1024;
                let mut history = self.transcript.lock();
                let retained = if bytes.len() > HISTORY {
                    &bytes[bytes.len() - HISTORY..]
                } else {
                    bytes
                };
                let discard = (history.len() + retained.len()).saturating_sub(HISTORY);
                history.drain(..discard);
                history.extend(retained.iter().copied());
                if crate::drivers::seat::visible(usize::from(self.backend == Backend::Display2)) {
                    console::write_display(format_args!("{output}"));
                }
            }
        }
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
        state.window = terminal_window_size();
        state.terminal.discipline.set_echo(true);
        self.generation.store(state.generation, Ordering::Relaxed);
        drop(state);
        #[cfg(not(host_model))]
        crate::scheduler::wake_all(self.tty.read_wait());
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
        if flush {
            state.flush_input();
        }
        state.settings = settings;
        state.terminal.discipline.set_echo(settings.echo());
        drop(state);
        #[cfg(not(host_model))]
        crate::scheduler::wake_all(self.tty.read_wait());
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
        Ok(())
    }

    pub(crate) fn window(&self) -> FsResult<[u8; WINSIZE_SIZE]> {
        let state = self.tty.state.lock();
        self.check(&state)?;
        Ok(state.window)
    }

    pub(crate) fn set_window(&self, window: [u8; WINSIZE_SIZE]) -> FsResult<()> {
        let mut state = self.tty.state.lock();
        self.check(&state)?;
        state.window = window;
        Ok(())
    }

    #[cfg(host_model)]
    pub fn feed_input(&self, bytes: &[u8]) {
        for &byte in bytes {
            self.tty.state.lock().push_input(byte);
        }
    }

    #[cfg(host_model)]
    pub fn take_output(&self) -> Vec<u8> {
        core::mem::take(&mut self.tty.state.lock().output)
    }

    fn read_as(&self, buffer: &mut [u8], current_job: impl Fn() -> Option<Job>) -> FsResult<usize> {
        loop {
            let mut echo = Vec::new();
            let read = {
                let mut state = self.tty.state.lock();
                self.check(&state)?;
                let job = current_job();
                if !state.terminal.permits_read(job) {
                    return Err(Errno::EIO);
                }
                if buffer.is_empty() {
                    return Ok(0);
                }
                #[cfg(not(host_model))]
                if crate::scheduler::signal_pending() {
                    return Err(Errno::EINTR);
                }
                if state.terminal.take_interrupted_read(job) {
                    return Err(Errno::EINTR);
                }
                if state.interrupts.is_empty() {
                    if state.settings.canonical() {
                        // Leave later records queued so login can flush typeahead.
                        let settings = state.settings;
                        while !state.terminal.discipline.has_input() {
                            let Some(byte) = state.raw.pop_front() else {
                                break;
                            };
                            if let Some(value) = settings.map_input(byte) {
                                state.terminal.discipline.input_canonical(
                                    value,
                                    &mut echo,
                                    settings.editing(),
                                );
                            }
                        }
                        #[cfg(host_model)]
                        state.output.extend_from_slice(&echo);
                        state.terminal.discipline.read(buffer)
                    } else {
                        let settings = state.settings;
                        let (minimum, _) = settings.read_timing();
                        let mut count = 0;
                        while count < buffer.len() {
                            let Some(byte) = state.raw.pop_front() else {
                                break;
                            };
                            let Some(value) = settings.map_input(byte) else {
                                continue;
                            };
                            buffer[count] = value;
                            count += 1;
                            if settings.echo() {
                                echo.push(value);
                            }
                        }
                        #[cfg(host_model)]
                        state.output.extend_from_slice(&echo);
                        if count > 0 || minimum == 0 {
                            Some(count)
                        } else {
                            None
                        }
                    }
                } else {
                    None
                }
            };
            #[cfg(not(host_model))]
            self.tty.write_output(&echo);
            if let Some(count) = read {
                return Ok(count);
            }
            #[cfg(host_model)]
            return Ok(0);
            #[cfg(not(host_model))]
            crate::scheduler::wait_event(self.tty.read_wait(), || {
                let state = self.tty.state.lock();
                self.check(&state).is_err()
                    || !state.terminal.permits_read(current_job())
                    || state.terminal.interrupted_read.is_some()
                    || crate::scheduler::signal_pending()
                    || (state.interrupts.is_empty() && !state.raw.is_empty())
            });
        }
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
                crate::scheduler::spawn_kernel_task(interrupt_worker, "terminal-interrupt");
            }
            crate::scheduler::wake_all(self.tty.read_wait());
        }
        result
    }

    fn set_echo(&self, enabled: bool, flush: bool) -> FsResult<()> {
        let mut state = self.tty.state.lock();
        self.check(&state)?;
        if flush {
            state.flush_input();
        }
        state.settings = state.settings.with_echo(enabled);
        state.terminal.discipline.set_echo(enabled);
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

    fn read_at(&self, _offset: u64, buffer: &mut [u8]) -> FsResult<usize> {
        #[cfg(not(host_model))]
        let current_job = crate::scheduler::current_job;
        #[cfg(host_model)]
        let current_job = || None;
        self.read_as(buffer, current_job)
    }

    fn write_at(&self, _offset: u64, bytes: &[u8]) -> FsResult<usize> {
        #[cfg(host_model)]
        {
            let mut state = self.tty.state.lock();
            self.check(&state)?;
            state.output.extend_from_slice(bytes);
        }
        #[cfg(not(host_model))]
        {
            self.check_current()?;
            self.tty.write_output(bytes);
        }
        Ok(bytes.len())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Route a byte from a physical input source. Safe in an interrupt handler.
#[cfg(not(host_model))]
pub(crate) fn push_input(backend: Backend, byte: u8) {
    let tty = SYSTEM
        .lock()
        .as_ref()
        .and_then(|ttys| ttys.input(backend))
        .cloned();
    if let Some(tty) = tty {
        let interrupt = tty.state.lock().push_input(byte);
        if interrupt {
            crate::scheduler::wake_one(&INTERRUPT_WAIT);
        } else {
            crate::scheduler::wake_one(tty.read_wait());
        }
    }
}

/// Update the local clipboard and queue a complete paste as terminal input.
#[cfg(not(host_model))]
#[cfg(feature = "gpm")]
pub(crate) fn mouse_input(update: impl FnOnce(&mut Vec<u8>) -> bool) {
    let tty = SYSTEM
        .lock()
        .as_ref()
        .and_then(|ttys| ttys.input(Backend::Display))
        .cloned();
    if let Some(tty) = tty {
        let mut state = tty.state.lock();
        let State {
            clipboard,
            raw,
            terminal,
            ..
        } = &mut *state;
        if update(clipboard)
            && terminal.echo()
            && !clipboard.is_empty()
            && clipboard.len() <= RAW_CAPACITY - raw.len()
        {
            raw.extend(clipboard.iter().copied());
            drop(state);
            crate::scheduler::wake_one(tty.read_wait());
        }
    }
}

#[cfg(not(host_model))]
pub(crate) fn wake_readers() {
    for queue in &READ_WAIT {
        crate::scheduler::wake_all(queue);
    }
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
            crate::scheduler::wake_all(tty.read_wait());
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
    let mut byte = None;
    crate::scheduler::wait_event(tty.read_wait(), || {
        byte = tty.state.lock().raw.pop_front();
        byte.is_some()
    });
    char::from(byte.expect("console wait returned without a byte"))
}

#[cfg(not(host_model))]
#[cfg(feature = "boot-test")]
pub(crate) fn input_lock_masks_interrupts() -> bool {
    let tty = system_console();
    let _state = tty.state.lock();
    !crate::arch::x86_64::cpu::interrupts_enabled()
}

#[cfg(not(host_model))]
fn interrupt_worker() -> ! {
    let ttys = SYSTEM.lock().clone().expect("devfs has physical terminals");
    loop {
        crate::scheduler::wait_event(&INTERRUPT_WAIT, || {
            ttys.endpoints()
                .any(|tty| !tty.state.lock().interrupts.is_empty())
        });
        for tty in ttys.endpoints() {
            let (event, echo) = {
                let state = tty.state.lock();
                (state.interrupts.front().copied(), state.terminal.echo())
            };
            let Some(event) = event else { continue };
            // Keep readers asleep until the interrupt echo is written.
            if echo {
                tty.write_output(b"^C\n");
            }
            let mut state = tty.state.lock();
            if state.interrupts.front() != Some(&event) {
                continue;
            }
            state.interrupts.pop_front();
            if state.generation == event.generation
                && state
                    .terminal
                    .foreground
                    .is_some_and(|job| job.session == event.job.session)
            {
                state.terminal.interrupt(event.job);
                // Serialize signal delivery against renewal of this terminal.
                crate::scheduler::interrupt_group(event.job);
            }
            drop(state);
            crate::scheduler::wake_all(tty.read_wait());
        }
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
        console
            .with_terminal(|state| state.attach(shell.group, shell))
            .unwrap();
        console
            .with_terminal(|state| state.set_foreground(shell, command.group, |job| job == command))
            .unwrap();
        console.feed_input(b"hello\n");
        let mut buffer = [0; 16];
        assert_eq!(
            console.read_as(&mut buffer, || Some(shell)),
            Err(Errno::EIO)
        );
        assert_eq!(console.read_as(&mut buffer, || Some(command)), Ok(6));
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
            let keyboard = ttys.input(Backend::Display).unwrap();
            let serial = ttys.input(Backend::Serial).unwrap();
            keyboard.state.lock().push_input(b'k');
            serial.state.lock().push_input(b's');
            assert!(Arc::ptr_eq(serial, ttys.console()));
            assert_eq!(keyboard.state.lock().raw.pop_front(), Some(b'k'));
            assert_eq!(serial.state.lock().raw.pop_front(), Some(b's'));
            assert!(keyboard.state.lock().raw.is_empty());
            assert_eq!(Arc::ptr_eq(keyboard, serial), shared);
        }
        let ttys = PhysicalTtys::new(&Arc::new(Sessions::new()), false, true, false);
        assert!(ttys.input(Backend::Serial).is_none());
        assert!(Arc::ptr_eq(
            ttys.input(Backend::Display).unwrap(),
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
            .with_terminal(|tty| tty.attach(screen_job.session, screen_job))
            .unwrap();
        port.with_terminal(|tty| tty.attach(port_job.session, port_job))
            .unwrap();
        screen.feed_input(b"stale\n");
        port.feed_input(b"serial\n");
        screen.set_echo(false, true).unwrap();
        screen.feed_input(b"secret\n");
        let mut buffer = [0; 32];
        assert_eq!(
            screen.read_as(&mut buffer, || Some(port_job)),
            Err(Errno::EIO)
        );
        assert_eq!(screen.read_as(&mut buffer, || Some(screen_job)), Ok(7));
        assert_eq!(&buffer[..7], b"secret\n");
        assert!(screen.take_output().is_empty());
        assert_eq!(
            system_console.read_as(&mut buffer, || Some(port_job)),
            Ok(7)
        );
        assert_eq!(&buffer[..7], b"serial\n");
        assert_eq!(port.take_output(), b"serial\n");

        screen.feed_input(b"partial\x03");
        assert_eq!(screen.tty.state.lock().interrupts[0].job, screen_job);
        assert!(port.tty.state.lock().interrupts.is_empty());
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
        assert_eq!(screen.tty.state.lock().interrupts[0].job, screen_job);
        assert_eq!(
            screen.with_terminal(|tty| tty.foreground(screen_job)),
            Ok(screen_job.group)
        );
    }
}

#[cfg(not(host_model))]
pub(crate) fn local_vts() -> bool {
    SYSTEM
        .lock()
        .as_ref()
        .is_some_and(|ttys| ttys.display2.is_some())
}

#[cfg(not(host_model))]
pub(crate) fn redraw_vt(vt: usize) {
    let tty = SYSTEM.lock().as_ref().and_then(|ttys| {
        if vt == 0 {
            ttys.display.clone()
        } else {
            ttys.display2.clone()
        }
    });
    if let Some(tty) = tty {
        let mut history = tty.transcript.lock();
        let text = alloc::string::String::from_utf8_lossy(history.make_contiguous());
        crate::drivers::console::clear_screen();
        crate::drivers::console::write_display(format_args!("{text}"));
    }
}
