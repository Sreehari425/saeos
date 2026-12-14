//! Device files: `/dev/null`, `/dev/zero`, `/dev/urandom`, `/dev/console`,
//! `/dev/dsp`, the numbered framebuffers, and the terminal devices.
//! Devices are ordinary inodes, so they use the same `open` / `write` path
//! as files; `/dev/dsp` and `/dev/fb0` hand each open its own inode
//! (`sound/mod.rs`, `drivers/fb.rs`).

use super::block::{BlockDevice, registered_devices};
use super::credentials::{Credentials, Permissions};
use super::errno::{Errno, FsResult};
use super::file::OpenFlags;
use super::inode::{DirEntry, FileSystem, Inode, InodeKind, Stat, new_fs_id};
use super::lock::Mutex;
pub use super::physical_tty::ConsoleFile;
use super::physical_tty::{PhysicalTty, PhysicalTtys};
use super::pty::{PtyDirectory, PtyMux};
use super::terminal::Sessions;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Device {
    /// Reads are end of file; writes are discarded.
    Null,
    /// Reads return zeros; writes are discarded.
    Zero,
    /// Reads bytes from the kernel CSPRNG; writes are rejected.
    Urandom,
    /// A physical terminal or the system console alias.
    Console,
    /// Per-session controlling terminal alias (`/dev/tty`).
    ControllingTty,
    /// Sound output (OSS): each open gets the card through
    /// `sound::open`; `ENODEV` without a card.
    Dsp,
    /// The framebuffer (`drivers/fb.rs`): `ENODEV` without one.
    Fb(usize),
    #[cfg(not(host_model))]
    Display(usize),
    #[cfg(not(host_model))]
    Gpu(usize),
    #[cfg(not(host_model))]
    Vfio,
}

const DEVICES: [(&str, Device); 6] = [
    ("console", Device::Console),
    ("urandom", Device::Urandom),
    ("dsp", Device::Dsp),
    ("fb0", Device::Fb(0)),
    ("null", Device::Null),
    ("zero", Device::Zero),
];

struct DeviceNode {
    ino: u64,
    fs_id: u64,
    device: Device,
    permissions: Mutex<Permissions>,
    console: Option<Arc<PhysicalTty>>,
    sessions: Option<Arc<Sessions>>,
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
            #[cfg(not(host_model))]
            Device::Display(_) | Device::Gpu(_) | Device::Vfio => Err(Errno::EINVAL),
            Device::Console | Device::ControllingTty | Device::Dsp | Device::Fb(_) => {
                Err(Errno::EINVAL)
            }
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
        matches!(self.device, Device::Console | Device::ControllingTty)
    }

    fn open(
        &self,
        _flags: OpenFlags,
        _credentials: &Credentials,
    ) -> FsResult<Option<Arc<dyn Inode>>> {
        if let Some(console) = &self.console {
            return Ok(Some(ConsoleFile::open(console, self.stat())));
        }
        if self.device == Device::ControllingTty {
            let sessions = self.sessions.as_ref().ok_or(Errno::ENXIO)?;
            #[cfg(not(host_model))]
            {
                let session = crate::scheduler::current_job()
                    .map(|job| job.session)
                    .ok_or(Errno::ENXIO)?;
                return sessions.open_controlling(session).map(Some);
            }
            #[cfg(host_model)]
            return sessions.open_any_controlling().map(Some);
        }
        match self.device {
            #[cfg(not(host_model))]
            Device::Dsp => crate::sound::open(self.ino, self.fs_id).map(Some),
            #[cfg(not(host_model))]
            Device::Fb(index) => crate::drivers::fb::open(index, self.ino, self.fs_id).map(Some),
            #[cfg(not(host_model))]
            Device::Display(index) => crate::drivers::fb::open_native(index, self.stat()).map(Some),
            #[cfg(not(host_model))]
            Device::Gpu(index) => crate::drivers::fb::open_gpu(index, self.stat()).map(Some),
            #[cfg(not(host_model))]
            Device::Vfio => crate::drivers::vfio::open(self.stat(), _credentials).map(Some),
            #[cfg(host_model)]
            Device::Dsp | Device::Fb(_) => Err(Errno::ENODEV),
            _ => Ok(None),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct DeviceDirectory {
    ino: u64,
    fs_id: u64,
    nodes: Vec<(String, Arc<dyn Inode>)>,
}

impl Inode for DeviceDirectory {
    fn stat(&self) -> Stat {
        Stat {
            ino: self.ino,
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
            .find(|(node_name, _)| node_name == name)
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
                name: name.clone(),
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
    #[cfg(host_model)]
    pub fn new() -> Arc<Self> {
        Self::with_terminals(true, true, true)
    }

    pub(crate) fn with_terminals(shared: bool, display: bool, serial: bool) -> Arc<Self> {
        let fs_id = new_fs_id();
        let sessions = Arc::new(Sessions::new());
        let ttys = PhysicalTtys::new(&sessions, shared, display, serial);
        let mut nodes: Vec<(String, Arc<dyn Inode>)> = DEVICES
            .iter()
            .zip(2u64..)
            .map(|(&(name, device), ino)| {
                let mode = match device {
                    Device::Null | Device::Zero | Device::ControllingTty => 0o666,
                    Device::Urandom => 0o444,
                    #[cfg(not(host_model))]
                    Device::Display(_) | Device::Gpu(_) | Device::Vfio => 0o600,
                    Device::Console | Device::Dsp | Device::Fb(_) => 0o600,
                };
                let permissions = Mutex::new(Permissions::root(mode));
                (
                    name.to_string(),
                    Arc::new(DeviceNode {
                        ino,
                        fs_id,
                        device,
                        permissions,
                        console: (device == Device::Console).then(|| ttys.console().clone()),
                        sessions: None,
                    }) as Arc<dyn Inode>,
                )
            })
            .collect();
        #[cfg(not(host_model))]
        for index in 1..crate::drivers::fb::count() {
            nodes.push((
                alloc::format!("fb{index}"),
                Arc::new(DeviceNode {
                    ino: 1 + DEVICES.len() as u64 + index as u64,
                    fs_id,
                    device: Device::Fb(index),
                    permissions: Mutex::new(Permissions::root(0o600)),
                    console: None,
                    sessions: None,
                }),
            ));
        }
        #[cfg(not(host_model))]
        for index in 0..crate::drivers::fb::count() {
            nodes.push((
                alloc::format!("display{index}"),
                Arc::new(DeviceNode {
                    ino: (1u64 << 32) + index as u64,
                    fs_id,
                    device: Device::Display(index),
                    permissions: Mutex::new(Permissions::root(0o600)),
                    console: None,
                    sessions: None,
                }),
            ));
        }
        #[cfg(not(host_model))]
        {
            const GPU_DIRECTORY_INO: u64 = (1 << 33) + 64;
            let mut cards = Vec::new();
            for index in 0..crate::drivers::fb::gpu_count() {
                let ino = GPU_DIRECTORY_INO + 1 + index as u64 * 2;
                let modeset = Arc::new(DeviceNode {
                    ino: ino + 1,
                    fs_id,
                    device: Device::Gpu(index),
                    permissions: Mutex::new(Permissions::root(0o600)),
                    console: None,
                    sessions: None,
                });
                cards.push((
                    alloc::format!("{index}"),
                    Arc::new(DeviceDirectory {
                        ino,
                        fs_id,
                        nodes: alloc::vec![("modeset".to_string(), modeset)],
                    }) as Arc<dyn Inode>,
                ));
            }
            if !cards.is_empty() {
                nodes.push((
                    "gpu".to_string(),
                    Arc::new(DeviceDirectory {
                        ino: GPU_DIRECTORY_INO,
                        fs_id,
                        nodes: cards,
                    }),
                ));
            }
        }
        #[cfg(not(host_model))]
        nodes.push((
            "vfio".to_string(),
            Arc::new(DeviceNode {
                ino: (1u64 << 34) + 1,
                fs_id,
                device: Device::Vfio,
                permissions: Mutex::new(Permissions::root(0o600)),
                console: None,
                sessions: None,
            }),
        ));
        // Physical terminals have fixed inodes below the dynamic PTY inodes.
        if let Some(serial) = &ttys.serial {
            nodes.push((
                "ttyS0".to_string(),
                Arc::new(DeviceNode {
                    ino: 1u64 << 33,
                    fs_id,
                    device: Device::Console,
                    permissions: Mutex::new(Permissions::root(0o600)),
                    console: Some(serial.clone()),
                    sessions: None,
                }),
            ));
        }
        for (vt, terminal) in ttys.displays.iter().enumerate() {
            if let Some(terminal) = terminal {
                nodes.push((
                    alloc::format!("tty{}", vt + 1),
                    Arc::new(DeviceNode {
                        ino: (1u64 << 33) + 1 + vt as u64,
                        fs_id,
                        device: Device::Console,
                        permissions: Mutex::new(Permissions::root(0o600)),
                        console: Some(terminal.clone()),
                        sessions: None,
                    }),
                ));
            }
        }
        nodes.push((
            "tty".to_string(),
            Arc::new(DeviceNode {
                ino: (1u64 << 33) + 7,
                fs_id,
                device: Device::ControllingTty,
                permissions: Mutex::new(Permissions::root(0o666)),
                console: None,
                sessions: Some(sessions.clone()),
            }),
        ));
        #[cfg(not(host_model))]
        ttys.register();
        let pts = PtyDirectory::new(fs_id, sessions);
        nodes.push(("ptmx".to_string(), Arc::new(PtyMux::new(pts.clone()))));
        nodes.push(("pts".to_string(), pts));
        for (idx, (name, device)) in registered_devices().into_iter().enumerate() {
            nodes.push((
                name,
                Arc::new(BlockDeviceNode {
                    ino: (1u64 << 35) + idx as u64,
                    fs_id,
                    device,
                    permissions: Mutex::new(Permissions::root(0o600)),
                }),
            ));
        }
        Arc::new(Self {
            root: Arc::new(DeviceDirectory {
                ino: 1,
                fs_id,
                nodes,
            }),
        })
    }
}

struct BlockDeviceNode {
    ino: u64,
    fs_id: u64,
    device: Arc<dyn BlockDevice>,
    permissions: Mutex<Permissions>,
}

impl Inode for BlockDeviceNode {
    fn stat(&self) -> Stat {
        Stat {
            ino: self.ino,
            fs_id: self.fs_id,
            kind: InodeKind::BlockDevice,
            size: self.device.capacity_bytes(),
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
        InodeKind::BlockDevice
    }

    fn seekable(&self) -> bool {
        true
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let cap = self.device.capacity_bytes();
        if offset >= cap || buf.is_empty() {
            return Ok(0);
        }
        let to_read = (buf.len() as u64).min(cap - offset) as usize;
        let bs = self.device.block_size();
        if (offset as usize).is_multiple_of(bs) && to_read.is_multiple_of(bs) {
            self.device
                .read_blocks(offset / bs as u64, &mut buf[..to_read])?;
            return Ok(to_read);
        }
        let mut scratch = alloc::vec![0u8; bs];
        let mut done = 0usize;
        while done < to_read {
            let pos = offset + done as u64;
            let lba = pos / bs as u64;
            let off_in_blk = (pos % bs as u64) as usize;
            let take = (bs - off_in_blk).min(to_read - done);
            self.device.read_block(lba, &mut scratch)?;
            buf[done..done + take].copy_from_slice(&scratch[off_in_blk..off_in_blk + take]);
            done += take;
        }
        Ok(to_read)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> FsResult<usize> {
        if self.device.is_read_only() {
            return Err(Errno::EROFS);
        }
        let cap = self.device.capacity_bytes();
        if offset >= cap || buf.is_empty() {
            return Ok(0);
        }
        let to_write = (buf.len() as u64).min(cap - offset) as usize;
        let bs = self.device.block_size();
        if (offset as usize).is_multiple_of(bs) && to_write.is_multiple_of(bs) {
            self.device
                .write_blocks(offset / bs as u64, &buf[..to_write])?;
            return Ok(to_write);
        }
        let mut scratch = alloc::vec![0u8; bs];
        let mut done = 0usize;
        while done < to_write {
            let pos = offset + done as u64;
            let lba = pos / bs as u64;
            let off_in_blk = (pos % bs as u64) as usize;
            let take = (bs - off_in_blk).min(to_write - done);
            if take < bs {
                self.device.read_block(lba, &mut scratch)?;
            }
            scratch[off_in_blk..off_in_blk + take].copy_from_slice(&buf[done..done + take]);
            self.device.write_block(lba, &scratch)?;
            done += take;
        }
        Ok(to_write)
    }

    fn sync(&self, _data_only: bool) -> FsResult<()> {
        self.device.flush()
    }

    fn as_block_device(&self) -> Option<Arc<dyn BlockDevice>> {
        Some(self.device.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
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
