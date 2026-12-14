//! The VFS abstraction: every filesystem exposes its files, directories, and
//! devices as `Inode`s. The VFS (`vfs.rs`) owns everything generic: paths,
//! mounts, open-file offsets, and access-mode checks. A filesystem only
//! answers "read N bytes at offset O", "find child X", and so on.
//!
//! Every method has a default that fails with the errno Linux would return
//! for an inode that does not support it, so each filesystem implements only
//! what it supports.

use super::block::BlockDevice;
use super::credentials::{Credentials, Permissions};
use super::errno::{Errno, FsResult};
use super::file::OpenFlags;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;

/// Page-aligned physical memory mapped into userspace.
pub struct DeviceMapping {
    pub physical: u64,
    /// Optional per-page physical frame addresses for scatter-gather device
    /// mappings. When `Some`, page `i` maps `PhysFrame(frames[i])` instead of
    /// `PhysFrame(physical + i * PAGE_SIZE)`.
    pub frames: Option<Vec<u64>>,
    pub write_combining: bool,
    /// Strong uncacheable (`PCD=1, PWT=1`) for non-prefetchable PCI MMIO BARs.
    pub uncacheable: bool,
    /// If true, forked children do not inherit this device mapping (used for
    /// `/dev/vfio` BAR MMIO mappings).
    pub dontfork: bool,
    /// Keeps reclaimable backing alive while the page tables reference it.
    pub owner: Option<Arc<dyn Send + Sync>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InodeKind {
    File,
    Directory,
    CharDevice,
    BlockDevice,
    Symlink,
    Socket,
    Pipe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    /// Unique within its filesystem.
    pub ino: u64,
    /// Identifies the filesystem instance (`EXDEV` checks).
    pub fs_id: u64,
    pub kind: InodeKind,
    pub size: u64,
    pub nlink: u32,
    /// Nanoseconds since the Unix epoch. Zero means unavailable.
    pub mtime_ns: u64,
    pub permissions: Permissions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub ino: u64,
    pub kind: InodeKind,
}

pub trait Inode: Send + Sync + Any {
    fn stat(&self) -> Stat;

    fn permissions(&self) -> Permissions {
        self.stat().permissions
    }

    fn update_permissions(
        &self,
        _change: &dyn Fn(&mut Permissions) -> FsResult<()>,
    ) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    fn kind(&self) -> InodeKind {
        self.stat().kind
    }

    /// Read up to `buf.len()` bytes at `offset`; 0 means end of file.
    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> FsResult<usize> {
        Err(Errno::EISDIR)
    }

    /// Write `buf` at `offset`, growing the file if needed.
    fn write_at(&self, _offset: u64, _buf: &[u8]) -> FsResult<usize> {
        Err(Errno::EISDIR)
    }

    /// Credential-sensitive control files recheck authority on every write.
    fn write_at_as(&self, offset: u64, buf: &[u8], _credentials: &Credentials) -> FsResult<usize> {
        self.write_at(offset, buf)
    }

    fn truncate(&self, _size: u64) -> FsResult<()> {
        Err(Errno::EINVAL)
    }

    fn lookup(&self, _name: &str) -> FsResult<Arc<dyn Inode>> {
        Err(Errno::ENOTDIR)
    }

    fn create(
        &self,
        _name: &str,
        _kind: InodeKind,
        _permissions: Permissions,
    ) -> FsResult<Arc<dyn Inode>> {
        Err(Errno::ENOTDIR)
    }

    /// Remove a non-directory entry.
    fn unlink(&self, _name: &str) -> FsResult<()> {
        Err(Errno::ENOTDIR)
    }

    /// Remove an empty directory entry.
    fn rmdir(&self, _name: &str) -> FsResult<()> {
        Err(Errno::ENOTDIR)
    }

    /// Move entry `old` of this directory to `new` in `new_dir` (which the
    /// VFS guarantees is on the same filesystem).
    fn rename(&self, _old: &str, _new_dir: &Arc<dyn Inode>, _new: &str) -> FsResult<()> {
        Err(Errno::ENOTDIR)
    }

    /// Directory entries in a stable order.
    fn entries(&self) -> FsResult<Vec<DirEntry>> {
        Err(Errno::ENOTDIR)
    }

    /// Create a symbolic link named `name` pointing to `target`.
    fn symlink(
        &self,
        _name: &str,
        _target: &str,
        _permissions: Permissions,
    ) -> FsResult<Arc<dyn Inode>> {
        Err(Errno::EOPNOTSUPP)
    }

    /// Read the target path of a symbolic link.
    fn readlink(&self) -> FsResult<String> {
        Err(Errno::EINVAL)
    }

    /// Create a hard link named `name` in this directory pointing to `target`
    /// (which the VFS guarantees is on the same filesystem).
    fn link(&self, _name: &str, _target: &Arc<dyn Inode>) -> FsResult<()> {
        Err(Errno::EOPNOTSUPP)
    }

    /// Flush dirty file data (and metadata when `data_only` is false) to stable storage.
    fn sync(&self, _data_only: bool) -> FsResult<()> {
        Ok(())
    }

    /// Underlying block device if this inode is a block device node.
    fn as_block_device(&self) -> Option<Arc<dyn BlockDevice>> {
        None
    }

    /// Whether positive and negative directory lookups on this directory may
    /// be cached in the VFS dentry cache.
    fn cacheable_lookups(&self) -> bool {
        false
    }

    /// Optional hint that sequential reads are approaching `start_page..start_page + pages`.
    /// Returns the number of pages actually prefetched.
    fn advise_readahead(&self, _start_page: u64, _pages: u32) -> u32 {
        0
    }

    /// Update access and/or modification timestamps (`None` = omit).
    fn set_times(&self, _atime_ns: Option<u64>, _mtime_ns: Option<u64>) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    /// Whether `lseek` works: files and directories, not streams. A device
    /// that is memory (`/dev/fb0`) says yes.
    fn seekable(&self) -> bool {
        self.kind() != InodeKind::CharDevice
    }

    fn supports_nonblocking(&self) -> bool {
        false
    }

    fn read_stream(&self, buffer: &mut [u8], _nonblocking: bool) -> FsResult<usize> {
        self.read_at(0, buffer)
    }

    fn write_stream(&self, bytes: &[u8], _nonblocking: bool) -> FsResult<usize> {
        self.write_at(0, bytes)
    }

    fn poll_events(&self) -> i16 {
        use super::readiness::*;
        match self.kind() {
            InodeKind::File | InodeKind::Directory => POLLIN | POLLOUT,
            _ => POLLERR,
        }
    }

    /// Optional monotonic deadline (in nanoseconds) at which `poll_events()`
    /// will transition (e.g., an armed `timerfd`). Used by `poll` and `epoll_wait`.
    fn next_deadline_ns(&self) -> Option<u64> {
        None
    }

    /// Whether this is a terminal (`isatty`, terminal `ioctl`s).
    fn is_terminal(&self) -> bool {
        false
    }

    /// Stream I/O can block and has no file offset to serialize.
    fn is_stream(&self) -> bool {
        self.is_terminal()
    }

    /// Called by `open`. A device that keeps per-open state (`/dev/dsp`)
    /// returns a fresh inode for this open file, released when the last
    /// descriptor to it closes; `None` opens this inode itself.
    fn open(
        &self,
        _flags: OpenFlags,
        _credentials: &Credentials,
    ) -> FsResult<Option<Arc<dyn Inode>>> {
        Ok(None)
    }

    /// An `ioctl` whose argument is one `int`, in and/or out (the
    /// syscall copies it). Terminal ioctls are handled separately.
    fn ioctl(&self, _request: u64, _value: &mut i32) -> FsResult<()> {
        Err(Errno::ENOTTY)
    }

    /// An `ioctl` that fills in a struct (`FBIOGET_VSCREENINFO`, ...):
    /// its bytes, which the syscall copies to the argument. `None`: not a
    /// request this inode answers this way.
    fn ioctl_out(&self, _request: u64) -> FsResult<Option<Vec<u8>>> {
        Ok(None)
    }

    /// An ioctl with a fixed-size input copied by the syscall.
    fn ioctl_in(&self, _request: u64, _bytes: &[u8]) -> FsResult<()> {
        Err(Errno::ENOTTY)
    }

    /// A native ioctl with a bounded record copied by the syscall layer.
    fn ioctl_record(&self, _request: u64, _record: &mut [u8]) -> FsResult<u64> {
        Err(Errno::ENOTTY)
    }

    /// `mmap(MAP_SHARED)` of `length` bytes at `offset` on a memory-backed device.
    fn mmap(&self, _offset: u64, _length: u64) -> FsResult<DeviceMapping> {
        Err(Errno::ENODEV)
    }

    /// For filesystems that downcast directories (`rename`).
    fn as_any(&self) -> &dyn Any;
}

/// Filesystem-wide capacity and inode statistics (for `statfs` / `statvfs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsStat {
    pub fs_type: u64,
    pub bsize: u64,
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    pub namelen: u64,
}

impl Default for FsStat {
    fn default() -> Self {
        Self {
            fs_type: 0,
            bsize: 4096,
            blocks: 0,
            bfree: 0,
            bavail: 0,
            files: 0,
            ffree: 0,
            namelen: NAME_MAX as u64,
        }
    }
}

pub trait FileSystem: Send + Sync {
    fn root(&self) -> Arc<dyn Inode>;
    fn name(&self) -> &'static str;

    /// Whether to report this filesystem as a read-only mount.
    fn is_read_only(&self) -> bool {
        false
    }

    /// Capacity and inode counters (`statfs` / `statvfs`).
    fn statfs(&self) -> FsStat {
        FsStat::default()
    }

    /// Flush all dirty data and metadata for this filesystem to stable storage.
    fn sync(&self) -> FsResult<()> {
        Ok(())
    }

    /// Flush all dirty state and mark the filesystem cleanly unmounted.
    fn unmount(&self) -> FsResult<()> {
        self.sync()
    }
}

/// Longest name a directory entry may have.
pub const NAME_MAX: usize = 255;

/// Validate a single path component for creation.
pub fn check_name(name: &str) -> FsResult<()> {
    if name.is_empty() || name.contains('/') {
        Err(Errno::ENOENT)
    } else if name.len() > NAME_MAX {
        Err(Errno::ENAMETOOLONG)
    } else if name == "." || name == ".." {
        Err(Errno::EINVAL)
    } else {
        Ok(())
    }
}

static NEXT_FS_ID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// A fresh filesystem-instance id.
pub fn new_fs_id() -> u64 {
    NEXT_FS_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}
