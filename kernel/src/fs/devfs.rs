//! Device files: `/dev/null`, `/dev/zero`, `/dev/urandom`, `/dev/console`,
//! `/dev/dsp`, the numbered framebuffers, and the terminal devices.
//! Devices are ordinary inodes, so they use the same `open` / `write` path
//! as files; `/dev/dsp` and `/dev/fb0` hand each open its own inode
//! (`sound/mod.rs`, `drivers/fb.rs`).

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
            Device::Console | Device::Dsp | Device::Fb(_) => Err(Errno::EINVAL),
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
            return Ok(Some(ConsoleFile::open(console, self.stat())));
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
                    Device::Null | Device::Zero => 0o666,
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
                }),
            ));
        }
        #[cfg(not(host_model))]
        {
            const GPU_DIRECTORY_INO: u64 = (1 << 33) + 2;
            let mut cards = Vec::new();
            for index in 0..crate::drivers::fb::gpu_count() {
                let ino = GPU_DIRECTORY_INO + 1 + index as u64 * 2;
                let modeset = Arc::new(DeviceNode {
                    ino: ino + 1,
                    fs_id,
                    device: Device::Gpu(index),
                    permissions: Mutex::new(Permissions::root(0o600)),
                    console: None,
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
            }),
        ));
        // Physical terminals have fixed inodes below the dynamic PTY inodes.
        for (name, ino, terminal) in [
            ("tty1", 1u64 << 33, &ttys.display),
            ("tty2", (1u64 << 33) + 2, &ttys.display2),
            ("ttyS0", (1u64 << 33) + 1, &ttys.serial),
        ] {
            if let Some(terminal) = terminal {
                nodes.push((
                    name.to_string(),
                    Arc::new(DeviceNode {
                        ino,
                        fs_id,
                        device: Device::Console,
                        permissions: Mutex::new(Permissions::root(0o600)),
                        console: Some(terminal.clone()),
                    }),
                ));
            }
        }
        #[cfg(not(host_model))]
        ttys.register();
        let pts = PtyDirectory::new(fs_id, sessions);
        nodes.push(("ptmx".to_string(), Arc::new(PtyMux::new(pts.clone()))));
        nodes.push(("pts".to_string(), pts));
        Arc::new(Self {
            root: Arc::new(DeviceDirectory {
                ino: 1,
                fs_id,
                nodes,
            }),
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
