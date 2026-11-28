//! Device files: `/dev/null`, `/dev/zero`, `/dev/urandom`, `/dev/console`,
//! `/dev/dsp`, `/dev/fb0`.
//! Devices are ordinary inodes, so they use the same `open` / `write` path
//! as files; `/dev/dsp` and `/dev/fb0` hand each open its own inode
//! (`sound/mod.rs`, `drivers/fb.rs`).

use super::credentials::Permissions;
use super::errno::{Errno, FsResult};
use super::file::OpenFlags;
use super::inode::{DirEntry, FileSystem, Inode, InodeKind, Stat, new_fs_id};
use super::lock::Mutex;
#[cfg(not(host_model))]
use crate::drivers::{keyboard, tty::LineDiscipline};
use crate::process::Job;
use crate::task::ProcessId;
#[cfg(host_model)]
use crate::tty::LineDiscipline;
#[cfg(host_model)]
use alloc::collections::VecDeque;
use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(host_model)]
use super::lock::Mutex as ConsoleMutex;
#[cfg(not(host_model))]
use crate::sync::IrqSpinMutex as ConsoleMutex;

#[cfg(not(host_model))]
static PHYSICAL_CONSOLE: ConsoleMutex<Option<Arc<ConsoleMutex<ConsoleState>>>> =
    ConsoleMutex::new(None);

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
    console: Option<Arc<ConsoleMutex<ConsoleState>>>,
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

    fn open(&self, _flags: OpenFlags) -> FsResult<Option<Arc<dyn Inode>>> {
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
    discipline: LineDiscipline,
    generation: u64,
    foreground: Option<Job>,
    interrupted_read: Option<Job>,
    #[cfg(host_model)]
    input: VecDeque<u8>,
    #[cfg(host_model)]
    output: Vec<u8>,
}

impl ConsoleState {
    fn new() -> Self {
        Self {
            discipline: LineDiscipline::new(),
            generation: 0,
            foreground: None,
            interrupted_read: None,
            #[cfg(host_model)]
            input: VecDeque::new(),
            #[cfg(host_model)]
            output: Vec::new(),
        }
    }

    fn flush_input(&mut self) {
        self.discipline.flush_input();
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

    fn set_foreground(&mut self, foreground: Option<Job>) {
        if self.foreground != foreground {
            self.interrupted_read = None;
        }
        self.foreground = foreground;
        #[cfg(not(host_model))]
        keyboard::set_console_foreground(foreground.map(|job| keyboard::ConsoleInterrupt {
            generation: self.generation,
            job,
        }));
    }

    fn permits_read(&self, job: Option<Job>) -> bool {
        self.foreground.is_none() || self.foreground == job
    }
}

pub struct ConsoleFile {
    state: Arc<ConsoleMutex<ConsoleState>>,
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

    pub fn attach(&self, pid: ProcessId, job: Job) -> FsResult<()> {
        {
            let mut state = self.state.lock();
            self.check(&state)?;
            if job.session != pid || state.foreground.is_some() {
                return Err(Errno::EPERM);
            }
            state.set_foreground(Some(job));
        }
        #[cfg(not(host_model))]
        {
            use core::sync::atomic::AtomicBool;
            static WORKER_STARTED: AtomicBool = AtomicBool::new(false);
            if !WORKER_STARTED.swap(true, Ordering::Relaxed) {
                crate::scheduler::spawn_kernel_task(console_interrupt_worker, "console-interrupt");
            }
            crate::scheduler::wake_all(&keyboard::KEY_WAIT);
        }
        Ok(())
    }

    pub fn foreground(&self, caller: Job) -> FsResult<ProcessId> {
        let state = self.state.lock();
        self.check(&state)?;
        state
            .foreground
            .filter(|job| job.session == caller.session)
            .map(|job| job.group)
            .ok_or(Errno::ENOTTY)
    }

    pub fn set_foreground(
        &self,
        caller: Job,
        group: ProcessId,
        group_exists: impl FnOnce(Job) -> bool,
    ) -> FsResult<()> {
        {
            let mut state = self.state.lock();
            self.check(&state)?;
            if !state
                .foreground
                .is_some_and(|job| job.session == caller.session)
            {
                return Err(Errno::ENOTTY);
            }
            let job = Job {
                session: caller.session,
                group,
            };
            if !group_exists(job) {
                return Err(Errno::EPERM);
            }
            state.set_foreground(Some(job));
        }
        #[cfg(not(host_model))]
        crate::scheduler::wake_all(&keyboard::KEY_WAIT);
        Ok(())
    }

    pub fn echo(&self) -> FsResult<bool> {
        let state = self.state.lock();
        self.check(&state)?;
        Ok(state.discipline.echo())
    }

    pub fn set_echo(&self, enabled: bool, flush: bool) -> FsResult<()> {
        let mut state = self.state.lock();
        self.check(&state)?;
        if flush {
            state.flush_input();
        }
        state.discipline.set_echo(enabled);
        Ok(())
    }

    /// Bind this file to a fresh console generation and retire all older
    /// handles. The syscall checks that only root PID 1 can request this.
    pub fn renew(&self) -> FsResult<()> {
        {
            let mut state = self.state.lock();
            self.check(&state)?;
            state.generation = state.generation.checked_add(1).ok_or(Errno::EIO)?;
            state.set_foreground(None);
            state.flush_input();
            state.discipline.set_echo(true);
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
                if !state.permits_read(job) {
                    return Err(Errno::EIO);
                }
                if buffer.is_empty() {
                    return Ok(0);
                }
                #[cfg(not(host_model))]
                if crate::scheduler::sigint_pending() {
                    return Err(Errno::EINTR);
                }
                if state.interrupted_read.is_some() && state.interrupted_read == job {
                    state.interrupted_read = None;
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
                    while !state.discipline.has_input() {
                        let Some(byte) = state.next_byte() else { break };
                        state.discipline.input(byte, &mut echo);
                    }
                    #[cfg(host_model)]
                    state.output.extend_from_slice(&echo);
                    state.discipline.read(buffer)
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
                    || !state.permits_read(current_job())
                    || state.interrupted_read.is_some()
                    || crate::scheduler::sigint_pending()
                    || (!keyboard::has_console_interrupt() && keyboard::has_key())
            });
        }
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
        if state.foreground.is_some_and(|job| job.session == session) {
            state.set_foreground(None);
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
                    .foreground
                    .is_some_and(|job| job.session == event.job.session)
                && state.discipline.echo()
        };
        if echo {
            print_console(b"^C\n");
        }
        {
            let mut state = console.lock();
            if !keyboard::take_console_interrupt(event)
                || state.generation != event.generation
                || !state
                    .foreground
                    .is_some_and(|job| job.session == event.job.session)
            {
                continue;
            }
            state.discipline.flush_input();
            if state.foreground == Some(event.job) {
                state.interrupted_read = Some(event.job);
            }
            // Queue the signal before releasing the console so renewal cannot
            // overtake a delivery to the old session.
            crate::scheduler::interrupt_group(event.job);
        }
        crate::scheduler::wake_all(&keyboard::KEY_WAIT);
    }
}

struct DeviceDirectory {
    fs_id: u64,
    nodes: Vec<(&'static str, Arc<DeviceNode>)>,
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
            .map(|(_, node)| node.clone() as Arc<dyn Inode>)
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
                ino: node.ino,
                kind: InodeKind::CharDevice,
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
        let console = Arc::new(ConsoleMutex::new(ConsoleState::new()));
        #[cfg(not(host_model))]
        {
            *PHYSICAL_CONSOLE.lock() = Some(console.clone());
        }
        let nodes = DEVICES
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
                    }),
                )
            })
            .collect();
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
        let inode = node.open(OpenFlags::READ_WRITE).unwrap().unwrap();
        let console = inode.as_any().downcast_ref::<ConsoleFile>().unwrap();
        let shell = Job {
            session: ProcessId(2),
            group: ProcessId(2),
        };
        let command = Job {
            session: shell.session,
            group: ProcessId(3),
        };
        console.attach(shell.group, shell).unwrap();
        console
            .set_foreground(shell, command.group, |job| job == command)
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
