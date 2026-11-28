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
#[cfg(host_model)]
use crate::tty::LineDiscipline;
#[cfg(host_model)]
use alloc::collections::VecDeque;
use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicU64, Ordering};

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
    console: Option<Arc<Mutex<ConsoleState>>>,
}

impl Inode for DeviceNode {
    fn stat(&self) -> Stat {
        Stat {
            ino: self.ino,
            fs_id: self.fs_id,
            kind: InodeKind::CharDevice,
            size: 0,
            nlink: 1,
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

    fn write(&mut self, bytes: &[u8]) {
        #[cfg(not(host_model))]
        crate::print!("{}", alloc::string::String::from_utf8_lossy(bytes));
        #[cfg(host_model)]
        self.output.extend_from_slice(bytes);
    }
}

pub struct ConsoleFile {
    state: Arc<Mutex<ConsoleState>>,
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
}

impl Inode for ConsoleFile {
    fn stat(&self) -> Stat {
        self.stat
    }

    fn is_terminal(&self) -> bool {
        true
    }

    fn read_at(&self, _offset: u64, buffer: &mut [u8]) -> FsResult<usize> {
        loop {
            {
                let mut state = self.state.lock();
                self.check(&state)?;
                if buffer.is_empty() {
                    return Ok(0);
                }
                let mut echo = Vec::new();
                // Leave later records in the raw queue. Login may flush
                // typeahead and disable echo after reading the username.
                while !state.discipline.has_input() {
                    let Some(byte) = state.next_byte() else {
                        break;
                    };
                    state.discipline.input(byte, &mut echo);
                }
                if !echo.is_empty() {
                    state.write(&echo);
                }
                if let Some(count) = state.discipline.read(buffer) {
                    return Ok(count);
                }
            }
            #[cfg(host_model)]
            return Ok(0);
            #[cfg(not(host_model))]
            crate::scheduler::wait_event(&keyboard::KEY_WAIT, || {
                self.check_current().is_err() || keyboard::has_key()
            });
        }
    }

    fn write_at(&self, _offset: u64, bytes: &[u8]) -> FsResult<usize> {
        let mut state = self.state.lock();
        self.check(&state)?;
        state.write(bytes);
        Ok(bytes.len())
    }

    fn as_any(&self) -> &dyn Any {
        self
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
                        console: (device == Device::Console)
                            .then(|| Arc::new(Mutex::new(ConsoleState::new()))),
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
