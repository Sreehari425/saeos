//! Device files: `/dev/null`, `/dev/zero`, `/dev/urandom`, `/dev/console`,
//! `/dev/dsp`, `/dev/fb0`, and the pseudoterminal devices.
//! Devices are ordinary inodes, so they use the same `open` / `write` path
//! as files; `/dev/dsp` and `/dev/fb0` hand each open its own inode
//! (`sound/mod.rs`, `drivers/fb.rs`).

use super::credentials::{Credentials, Permissions};
use super::errno::{Errno, FsResult};
use super::file::OpenFlags;
use super::inode::{DirEntry, FileSystem, Inode, InodeKind, Stat, new_fs_id};
use super::lock::Mutex;
use super::pty::{PtyDirectory, PtyMux};
use super::terminal::{Sessions, Terminal, TerminalLock, TerminalState};
#[cfg(not(host_model))]
use crate::drivers::keyboard;
use crate::process::Job;
#[cfg(any(not(host_model), test))]
use crate::task::ProcessId;
#[cfg(host_model)]
use alloc::collections::VecDeque;
use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(not(host_model))]
static PHYSICAL_CONSOLE: TerminalLock<Option<Arc<TerminalLock<ConsoleState>>>> =
    TerminalLock::new(None);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Device {
    /// Reads are end of file; writes are discarded.
    Null,
    /// Reads return zeros; writes are discarded.
    Zero,
    /// Reads bytes from the kernel CSPRNG; writes are rejected.
    Urandom,
    /// Reads are lines typed at the keyboard or serial port (through the
    /// line discipline, `drivers/tty.rs`); writes go to the screen and the
    /// serial console.
    Console,
    /// Sound output (OSS): each open gets the card through
    /// `sound::open`; `ENODEV` without a card.
    Dsp,
    /// The framebuffer (`drivers/fb.rs`): `ENODEV` without one.
    Fb,
}

const DEVICES: [(&str, Device); 6] = [
    ("console", Device::Console),
    ("urandom", Device::Urandom),
    ("dsp", Device::Dsp),
    ("fb0", Device::Fb),
    ("null", Device::Null),
    ("zero", Device::Zero),
];

struct DeviceNode {
    ino: u64,
    fs_id: u64,
    device: Device,
    permissions: Mutex<Permissions>,
    console: Option<Arc<TerminalLock<ConsoleState>>>,
}

impl Inode for DeviceNode {
    fn stat(&self) -> Stat {
        Stat {
            ino: self.ino,
            fs_id: self.fs_id,
            kind: InodeKind::CharDevice,
            size: 0,
            nlink: 1,
            mtime_ns: 0,
            permissions: self.permissions(),
        }
    }

    fn permissions(&self) -> Permissions {
        *self.permissions.lock()
    }

    fn update_permissions(
        &self,
        change: &dyn Fn(&mut Permissions) -> FsResult<()>,
    ) -> FsResult<()> {
        change(&mut self.permissions.lock())
    }

    fn kind(&self) -> InodeKind {
        InodeKind::CharDevice
    }

    fn read_at(&self, _offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        match self.device {
            Device::Null => Ok(0),
            Device::Zero => {
                buf.fill(0);
                Ok(buf.len())
            }
            Device::Urandom => crate::random::fill(buf),
            Device::Console | Device::Dsp | Device::Fb => Err(Errno::EINVAL),
        }
    }

    fn write_at(&self, _offset: u64, buf: &[u8]) -> FsResult<usize> {
        if self.device == Device::Urandom {
            return Err(Errno::EROFS);
        }
        Ok(buf.len())
    }

    fn truncate(&self, _size: u64) -> FsResult<()> {
        Err(Errno::EINVAL)
    }

    fn is_terminal(&self) -> bool {
        self.device == Device::Console
    }

    fn open(
        &self,
        _flags: OpenFlags,
        _credentials: &Credentials,
    ) -> FsResult<Option<Arc<dyn Inode>>> {
        if let Some(console) = &self.console {
            return Ok(Some(Arc::new(ConsoleFile {
                state: console.clone(),
                generation: AtomicU64::new(console.lock().generation),
                stat: self.stat(),
            })));
        }
        match self.device {
            #[cfg(not(host_model))]
            Device::Dsp => crate::sound::open(self.ino, self.fs_id).map(Some),
            #[cfg(not(host_model))]
            Device::Fb => crate::drivers::fb::open(self.ino, self.fs_id).map(Some),
            #[cfg(host_model)]
            Device::Dsp | Device::Fb => Err(Errno::ENODEV),
            _ => Ok(None),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The physical console shares one line discipline. Each file description
/// belongs to the generation that was active when it opened.
struct ConsoleState {
    terminal: TerminalState,
    generation: u64,
    #[cfg(host_model)]
    input: VecDeque<u8>,
    #[cfg(host_model)]
    output: Vec<u8>,
}

impl ConsoleState {
    fn new(sessions: Arc<Sessions>) -> Self {
        Self {
            terminal: TerminalState::new(sessions),
            generation: 0,
            #[cfg(host_model)]
            input: VecDeque::new(),
            #[cfg(host_model)]
            output: Vec::new(),
        }
    }

    fn flush_input(&mut self) {
        self.terminal.discipline.flush_input();
        #[cfg(not(host_model))]
        keyboard::flush_input();
        #[cfg(host_model)]
        self.input.clear();
    }

    fn next_byte(&mut self) -> Option<u8> {
        #[cfg(not(host_model))]
        return keyboard::pop_byte();
        #[cfg(host_model)]
        self.input.pop_front()
    }

    #[cfg(not(host_model))]
    fn sync_foreground(&self) {
        keyboard::set_console_foreground(self.terminal.foreground.map(|job| {
            keyboard::ConsoleInterrupt {
                generation: self.generation,
                job,
            }
        }));
    }
}

pub struct ConsoleFile {
    state: Arc<TerminalLock<ConsoleState>>,
    // Read and changed while holding the console lock, including on renewal.
    generation: AtomicU64,
    stat: Stat,
}

impl ConsoleFile {
    fn check(&self, state: &ConsoleState) -> FsResult<()> {
        if self.generation.load(Ordering::Relaxed) != state.generation {
            return Err(Errno::EIO);
        }
        Ok(())
    }

    pub fn check_current(&self) -> FsResult<()> {
        self.check(&self.state.lock())
    }

    /// Bind this file to a fresh console generation and retire all older
    /// handles. The syscall checks that only root PID 1 can request this.
    pub fn renew(&self) -> FsResult<()> {
        {
            let mut state = self.state.lock();
            self.check(&state)?;
            state.generation = state.generation.checked_add(1).ok_or(Errno::EIO)?;
            state.terminal.detach();
            #[cfg(not(host_model))]
            state.sync_foreground();
            state.flush_input();
            state.terminal.discipline.set_echo(true);
            self.generation.store(state.generation, Ordering::Relaxed);
        }
        #[cfg(not(host_model))]
        crate::scheduler::wake_all(&keyboard::KEY_WAIT);
        Ok(())
    }

    #[cfg(host_model)]
    pub fn feed_input(&self, bytes: &[u8]) {
        self.state.lock().input.extend(bytes);
    }

    #[cfg(host_model)]
    pub fn take_output(&self) -> Vec<u8> {
        core::mem::take(&mut self.state.lock().output)
    }

    fn read_as(&self, buffer: &mut [u8], current_job: impl Fn() -> Option<Job>) -> FsResult<usize> {
        loop {
            let mut echo = Vec::new();
            let read = {
                let mut state = self.state.lock();
                self.check(&state)?;
                let job = current_job();
                if !state.terminal.permits_read(job) {
                    return Err(Errno::EIO);
                }
                if buffer.is_empty() {
                    return Ok(0);
                }
                #[cfg(not(host_model))]
                if crate::scheduler::termination_pending().is_some() {
                    return Err(Errno::EINTR);
                }
                if state.terminal.take_interrupted_read(job) {
                    return Err(Errno::EINTR);
                }
                #[cfg(not(host_model))]
                let interrupt_pending = keyboard::has_console_interrupt();
                #[cfg(host_model)]
                let interrupt_pending = false;
                if interrupt_pending {
                    None
                } else {
                    // Leave later records queued so login can flush typeahead.
                    while !state.terminal.discipline.has_input() {
                        let Some(byte) = state.next_byte() else { break };
                        state.terminal.discipline.input(byte, &mut echo);
                    }
                    #[cfg(host_model)]
                    state.output.extend_from_slice(&echo);
                    state.terminal.discipline.read(buffer)
                }
            };
            #[cfg(not(host_model))]
            print_console(&echo);
            if let Some(count) = read {
                return Ok(count);
            }
            #[cfg(host_model)]
            return Ok(0);
            #[cfg(not(host_model))]
            crate::scheduler::wait_event(&keyboard::KEY_WAIT, || {
                let state = self.state.lock();
                self.check(&state).is_err()
                    || !state.terminal.permits_read(current_job())
                    || state.terminal.interrupted_read.is_some()
                    || crate::scheduler::termination_pending().is_some()
                    || (!keyboard::has_console_interrupt() && keyboard::has_key())
            });
        }
    }
}

impl Terminal for ConsoleFile {
    fn with_terminal<T>(
        &self,
        operation: impl FnOnce(&mut TerminalState) -> FsResult<T>,
    ) -> FsResult<T> {
        let mut state = self.state.lock();
        self.check(&state)?;
        #[cfg(not(host_model))]
        let previous = state.terminal.foreground;
        let result = operation(&mut state.terminal);
        #[cfg(not(host_model))]
        if state.terminal.foreground != previous {
            state.sync_foreground();
            drop(state);
            use core::sync::atomic::AtomicBool;
            static WORKER_STARTED: AtomicBool = AtomicBool::new(false);
            if !WORKER_STARTED.swap(true, Ordering::Relaxed) {
                crate::scheduler::spawn_kernel_task(console_interrupt_worker, "console-interrupt");
            }
            crate::scheduler::wake_all(&keyboard::KEY_WAIT);
        }
        result
    }

    fn set_echo(&self, enabled: bool, flush: bool) -> FsResult<()> {
        let mut state = self.state.lock();
        self.check(&state)?;
        if flush {
            state.flush_input();
        }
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
            let mut state = self.state.lock();
            self.check(&state)?;
            state.output.extend_from_slice(bytes);
        }
        #[cfg(not(host_model))]
        {
            self.check_current()?;
            print_console(bytes);
        }
        Ok(bytes.len())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(not(host_model))]
fn print_console(bytes: &[u8]) {
    if !bytes.is_empty() {
        crate::print!("{}", alloc::string::String::from_utf8_lossy(bytes));
    }
}

#[cfg(not(host_model))]
pub fn detach_console(session: ProcessId) {
    let console = PHYSICAL_CONSOLE.lock().clone();
    if let Some(console) = console {
        let mut state = console.lock();
        if state
            .terminal
            .foreground
            .is_some_and(|job| job.session == session)
        {
            state.terminal.detach();
            state.sync_foreground();
            state.flush_input();
            drop(state);
            crate::scheduler::wake_all(&keyboard::KEY_WAIT);
        }
    }
}

#[cfg(not(host_model))]
fn console_interrupt_worker() -> ! {
    let console = PHYSICAL_CONSOLE
        .lock()
        .clone()
        .expect("devfs has a console");
    loop {
        crate::scheduler::wait_event(
            &keyboard::CONSOLE_INTERRUPT_WAIT,
            keyboard::has_console_interrupt,
        );
        let Some(event) = keyboard::peek_console_interrupt() else {
            continue;
        };
        // Leave the event queued until after echo, so readers cannot redraw
        // ahead of it. The screen output locks must be taken with IRQs on.
        let echo = {
            let state = console.lock();
            state.generation == event.generation
                && state
                    .terminal
                    .foreground
                    .is_some_and(|job| job.session == event.job.session)
                && state.terminal.discipline.echo()
        };
        if echo {
            print_console(b"^C\n");
        }
        {
            let mut state = console.lock();
            if !keyboard::take_console_interrupt(event)
                || state.generation != event.generation
                || !state
                    .terminal
                    .foreground
                    .is_some_and(|job| job.session == event.job.session)
            {
                continue;
            }
            state.terminal.interrupt(event.job);
            // Queue the signal before releasing the console so renewal cannot
            // overtake a delivery to the old session.
            crate::scheduler::interrupt_group(event.job);
        }
        crate::scheduler::wake_all(&keyboard::KEY_WAIT);
    }
}

struct DeviceDirectory {
    fs_id: u64,
    nodes: Vec<(&'static str, Arc<dyn Inode>)>,
}

impl Inode for DeviceDirectory {
    fn stat(&self) -> Stat {
        Stat {
            ino: 1,
            fs_id: self.fs_id,
            kind: InodeKind::Directory,
            size: 0,
            nlink: 2,
            mtime_ns: 0,
            permissions: Permissions::root(0o755),
        }
    }

    fn kind(&self) -> InodeKind {
        InodeKind::Directory
    }

    fn lookup(&self, name: &str) -> FsResult<Arc<dyn Inode>> {
        self.nodes
            .iter()
            .find(|(node_name, _)| *node_name == name)
            .map(|(_, node)| node.clone())
            .ok_or(Errno::ENOENT)
    }

    // The device set is fixed: nothing can be added or removed.
    fn create(
        &self,
        _name: &str,
        _kind: InodeKind,
        _permissions: Permissions,
    ) -> FsResult<Arc<dyn Inode>> {
        Err(Errno::EROFS)
    }

    fn unlink(&self, _name: &str) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    fn rmdir(&self, _name: &str) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    fn rename(&self, _old: &str, _new_dir: &Arc<dyn Inode>, _new: &str) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    fn entries(&self) -> FsResult<Vec<DirEntry>> {
        Ok(self
            .nodes
            .iter()
            .map(|(name, node)| DirEntry {
                name: name.to_string(),
                ino: node.stat().ino,
                kind: node.kind(),
            })
            .collect())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub struct DevFs {
    root: Arc<DeviceDirectory>,
}

impl DevFs {
    pub fn new() -> Arc<Self> {
        let fs_id = new_fs_id();
        let sessions = Arc::new(Sessions::new());
        let console = Arc::new(TerminalLock::new(ConsoleState::new(sessions.clone())));
        #[cfg(not(host_model))]
        {
            *PHYSICAL_CONSOLE.lock() = Some(console.clone());
        }
        let mut nodes: Vec<(&'static str, Arc<dyn Inode>)> = DEVICES
            .iter()
            .zip(2u64..)
            .map(|(&(name, device), ino)| {
                let mode = match device {
                    Device::Null | Device::Zero => 0o666,
                    Device::Urandom => 0o444,
                    Device::Console | Device::Dsp | Device::Fb => 0o600,
                };
                let permissions = Mutex::new(Permissions::root(mode));
                (
                    name,
                    Arc::new(DeviceNode {
                        ino,
                        fs_id,
                        device,
                        permissions,
                        console: (device == Device::Console).then(|| console.clone()),
                    }) as Arc<dyn Inode>,
                )
            })
            .collect();
        let pts = PtyDirectory::new(fs_id, sessions);
        nodes.push(("ptmx", Arc::new(PtyMux::new(pts.clone()))));
        nodes.push(("pts", pts));
        Arc::new(Self {
            root: Arc::new(DeviceDirectory { fs_id, nodes }),
        })
    }
}

impl FileSystem for DevFs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn name(&self) -> &'static str {
        "devfs"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
