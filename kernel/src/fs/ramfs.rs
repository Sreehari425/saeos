//! An in-memory filesystem: the root filesystem that the initramfs is
//! unpacked into, and the reference implementation of the `Inode` traits.
//!
//! Files are refcounted byte vectors and directories are sorted maps, so
//! listings are deterministic. A snapshot preserves a file's current bytes
//! across later writes. All retained file bytes count against the mount limit.
//!
//! Lock order: a directory's entry map before any of its descendants'. A
//! rename between two directories holds the per-filesystem rename lock (so
//! the tree's shape cannot change underneath it) and locks an ancestor before
//! its descendant, or the lower inode number first when they are unrelated,
//! as Linux's `lock_rename` does. Parent links have their own lock and are
//! only read with entry maps unlocked.

use super::credentials::Permissions;
use super::errno::{Errno, FsResult};
use super::inode::{
    DirEntry, FileSystem, FsStat, Inode, InodeKind, NAME_MAX, Stat, check_name, new_fs_id,
};
use super::lock::Mutex;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Default byte limit for a ramfs mount.
pub const DEFAULT_LIMIT: u64 = 64 << 20;

/// The root filesystem's limit on a machine with `usable` bytes of RAM:
/// half of it, as Linux's tmpfs (a video and its sound can be ~55 MB),
/// and never less than [`DEFAULT_LIMIT`].
pub fn root_limit(usable: u64) -> u64 {
    (usable / 2).max(DEFAULT_LIMIT)
}

struct Shared {
    fs_id: u64,
    next_ino: AtomicU64,
    used: AtomicU64,
    limit: u64,
    realtime_ns: fn() -> Option<u64>,
    /// Serializes renames: only rename changes which directory is whose
    /// parent, so ancestry checks stay valid while it is held.
    rename_lock: Mutex<()>,
}

impl Shared {
    fn mtime_now(&self) -> u64 {
        (self.realtime_ns)().unwrap_or(0)
    }

    fn allocate_ino(&self) -> u64 {
        self.next_ino.fetch_add(1, Ordering::Relaxed)
    }

    /// Account for `bytes` more file data, or fail with `ENOSPC`.
    fn reserve(&self, bytes: u64) -> FsResult<()> {
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes).filter(|total| *total <= self.limit)
            })
            .map(|_| ())
            .map_err(|_| Errno::ENOSPC)
    }

    fn release(&self, bytes: u64) {
        self.used.fetch_sub(bytes, Ordering::AcqRel);
    }
}

pub struct RamFs {
    root: Arc<RamDir>,
    shared: Arc<Shared>,
}

impl RamFs {
    pub fn new() -> Arc<Self> {
        Self::with_limit(DEFAULT_LIMIT)
    }

    pub fn with_limit(limit: u64) -> Arc<Self> {
        #[cfg(not(host_model))]
        let realtime_ns = crate::time::realtime_ns;
        #[cfg(host_model)]
        let realtime_ns = || None;
        Self::with_limit_and_clock(limit, realtime_ns)
    }

    pub(crate) fn with_limit_and_clock(limit: u64, realtime_ns: fn() -> Option<u64>) -> Arc<Self> {
        let shared = Arc::new(Shared {
            fs_id: new_fs_id(),
            next_ino: AtomicU64::new(1),
            used: AtomicU64::new(0),
            limit,
            realtime_ns,
            rename_lock: Mutex::new(()),
        });
        let root = RamDir::new(
            &shared,
            Weak::new(),
            Permissions::root(0o755),
            shared.mtime_now(),
        );
        Arc::new(Self { root, shared })
    }

    /// File bytes currently stored, including retained snapshot data.
    pub fn used_bytes(&self) -> u64 {
        self.shared.used.load(Ordering::Acquire)
    }
}

impl FileSystem for RamFs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn name(&self) -> &'static str {
        "ramfs"
    }

    fn statfs(&self) -> FsStat {
        let total_blocks = self.shared.limit / 4096;
        let used_blocks = self.shared.used.load(Ordering::Relaxed).div_ceil(4096);
        let free_blocks = total_blocks.saturating_sub(used_blocks);
        FsStat {
            fs_type: 0x8584_58f6, // RAMFS_MAGIC
            bsize: 4096,
            blocks: total_blocks,
            bfree: free_blocks,
            bavail: free_blocks,
            files: 0,
            ffree: 0,
            namelen: NAME_MAX as u64,
        }
    }
}

/// A generation of a regular file. The inode may edit it in place only
/// while it has the sole reference.
pub struct FileSnapshot {
    id: u64,
    shared: Arc<Shared>,
    bytes: Vec<u8>,
    #[cfg(not(host_model))]
    cached: AtomicBool,
}

impl Drop for FileSnapshot {
    fn drop(&mut self) {
        self.invalidate_cached_pages();
        self.shared.release(self.bytes.len() as u64);
    }
}

impl FileSnapshot {
    fn next_id() -> u64 {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    }

    fn empty(shared: &Arc<Shared>) -> Self {
        Self {
            id: Self::next_id(),
            shared: shared.clone(),
            bytes: Vec::new(),
            #[cfg(not(host_model))]
            cached: AtomicBool::new(false),
        }
    }

    /// Identifies this immutable generation across files and mounts.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[cfg(not(host_model))]
    pub(crate) fn mark_cached(&self) {
        self.cached.store(true, Ordering::Relaxed);
    }

    fn invalidate_cached_pages(&mut self) {
        #[cfg(not(host_model))]
        if core::mem::replace(self.cached.get_mut(), false) {
            crate::mm::image::invalidate(self.id);
        }
    }

    /// Resize to `new_length`, keeping the byte accounting exact.
    fn resize(&mut self, new_length: usize) -> FsResult<()> {
        let old_length = self.bytes.len();
        if new_length > old_length {
            let grow = new_length - old_length;
            self.shared.reserve(grow as u64)?;
            if self.bytes.try_reserve(grow).is_err() {
                self.shared.release(grow as u64);
                return Err(Errno::ENOSPC);
            }
            self.bytes.resize(new_length, 0);
        } else if new_length < old_length {
            self.bytes.truncate(new_length);
            self.bytes.shrink_to_fit();
            self.shared.release((old_length - new_length) as u64);
        }
        Ok(())
    }

    fn edit(
        current: &mut Arc<Self>,
        new_length: usize,
        change: impl FnOnce(&mut [u8]),
    ) -> FsResult<()> {
        if let Some(generation) = Arc::get_mut(current) {
            generation.resize(new_length)?;
            change(&mut generation.bytes);
            generation.invalidate_cached_pages();
            generation.id = Self::next_id();
        } else {
            // Charge the new bytes separately while snapshots own the old
            // generation. Dropping the new generation rolls back any charge
            // if allocation fails.
            let mut generation = Self::empty(&current.shared);
            generation.resize(new_length)?;
            let retained = current.bytes.len().min(new_length);
            generation.bytes[..retained].copy_from_slice(&current.bytes[..retained]);
            change(&mut generation.bytes);
            *current = Arc::try_new(generation).map_err(|_| Errno::ENOSPC)?;
        }
        Ok(())
    }
}

pub struct RamFile {
    ino: u64,
    shared: Arc<Shared>,
    data: Mutex<Arc<FileSnapshot>>,
    // Read and changed with `data` locked.
    mtime_ns: AtomicU64,
    permissions: Mutex<Permissions>,
}

impl RamFile {
    /// Pin the current bytes without copying them or holding the file lock.
    pub fn snapshot(&self) -> Arc<FileSnapshot> {
        Arc::clone(&self.data.lock())
    }
}

impl Inode for RamFile {
    fn stat(&self) -> Stat {
        let data = self.data.lock();
        let size = data.bytes.len() as u64;
        let mtime_ns = self.mtime_ns.load(Ordering::Relaxed);
        drop(data);
        Stat {
            ino: self.ino,
            fs_id: self.shared.fs_id,
            kind: InodeKind::File,
            size,
            nlink: 1,
            mtime_ns,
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
        InodeKind::File
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let generation = self.data.lock();
        let data = generation.bytes();
        let Ok(start) = usize::try_from(offset) else {
            return Ok(0);
        };
        if start >= data.len() {
            return Ok(0);
        }
        let count = buf.len().min(data.len() - start);
        buf[..count].copy_from_slice(&data[start..start + count]);
        Ok(count)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> FsResult<usize> {
        let start = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
        let end = start.checked_add(buf.len()).ok_or(Errno::EINVAL)?;
        let mut data = self.data.lock();
        let old_length = data.bytes.len();
        if buf.is_empty() && end <= old_length {
            return Ok(0);
        }
        FileSnapshot::edit(&mut data, old_length.max(end), |bytes| {
            bytes[start..end].copy_from_slice(buf);
        })?;
        self.mtime_ns
            .store(self.shared.mtime_now(), Ordering::Relaxed);
        Ok(buf.len())
    }

    fn truncate(&self, size: u64) -> FsResult<()> {
        let size = usize::try_from(size).map_err(|_| Errno::EINVAL)?;
        let mut data = self.data.lock();
        if size != data.bytes.len() {
            FileSnapshot::edit(&mut data, size, |_| {})?;
        }
        self.mtime_ns
            .store(self.shared.mtime_now(), Ordering::Relaxed);
        Ok(())
    }

    fn set_times(&self, _atime_ns: Option<u64>, mtime_ns: Option<u64>) -> FsResult<()> {
        if let Some(m) = mtime_ns {
            self.mtime_ns.store(m, Ordering::Relaxed);
        }
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub struct RamDir {
    ino: u64,
    shared: Arc<Shared>,
    this: Weak<RamDir>,
    parent: Mutex<Weak<RamDir>>,
    entries: Mutex<BTreeMap<String, Arc<dyn Inode>>>,
    // Read and changed with `entries` locked.
    mtime_ns: AtomicU64,
    permissions: Mutex<Permissions>,
    /// Set (with `entries` locked) when the directory is removed, so a task
    /// that already resolved it cannot create entries in it afterwards.
    dead: AtomicBool,
}

impl RamDir {
    fn new(
        shared: &Arc<Shared>,
        parent: Weak<RamDir>,
        permissions: Permissions,
        mtime_ns: u64,
    ) -> Arc<Self> {
        let ino = shared.allocate_ino();
        Arc::new_cyclic(|this| Self {
            ino,
            shared: shared.clone(),
            this: this.clone(),
            parent: Mutex::new(parent),
            entries: Mutex::new(BTreeMap::new()),
            mtime_ns: AtomicU64::new(mtime_ns),
            permissions: Mutex::new(permissions),
            dead: AtomicBool::new(false),
        })
    }

    /// Whether `self` is `ancestor` or lies below it.
    fn is_within(&self, ancestor: u64) -> bool {
        let mut current = self.this.upgrade();
        while let Some(directory) = current {
            if directory.ino == ancestor {
                return true;
            }
            current = directory.parent.lock().upgrade();
        }
        false
    }

    fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Acquire)
    }
}

#[cfg(not(host_model))]
impl RamDir {
    pub(crate) fn bind_socket(
        &self,
        name: &str,
        socket: &Arc<super::local::Socket>,
        permissions: Permissions,
    ) -> FsResult<()> {
        check_name(name)?;
        let mut entries = self.entries.lock();
        if self.is_dead() {
            return Err(Errno::ENOENT);
        }
        if entries.contains_key(name) {
            return Err(Errno::EADDRINUSE);
        }
        let mtime_ns = self.shared.mtime_now();
        let inode = super::local::Address::new(
            socket,
            Stat {
                ino: self.shared.allocate_ino(),
                fs_id: self.shared.fs_id,
                kind: InodeKind::Socket,
                size: 0,
                nlink: 1,
                mtime_ns,
                permissions,
            },
        );
        entries.insert(name.to_string(), Arc::new(inode));
        self.mtime_ns.store(mtime_ns, Ordering::Relaxed);
        Ok(())
    }
}

impl Inode for RamDir {
    fn stat(&self) -> Stat {
        let entries = self.entries.lock();
        let subdirectories = entries
            .values()
            .filter(|entry| entry.kind() == InodeKind::Directory)
            .count() as u32;
        let mtime_ns = self.mtime_ns.load(Ordering::Relaxed);
        drop(entries);
        Stat {
            ino: self.ino,
            fs_id: self.shared.fs_id,
            kind: InodeKind::Directory,
            size: 0,
            nlink: 2 + subdirectories,
            mtime_ns,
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
        InodeKind::Directory
    }

    fn lookup(&self, name: &str) -> FsResult<Arc<dyn Inode>> {
        self.entries.lock().get(name).cloned().ok_or(Errno::ENOENT)
    }

    fn create(
        &self,
        name: &str,
        kind: InodeKind,
        permissions: Permissions,
    ) -> FsResult<Arc<dyn Inode>> {
        check_name(name)?;
        let mut entries = self.entries.lock();
        if self.is_dead() {
            return Err(Errno::ENOENT);
        }
        if entries.contains_key(name) {
            return Err(Errno::EEXIST);
        }
        let mtime_ns = self.shared.mtime_now();
        let inode: Arc<dyn Inode> = match kind {
            InodeKind::File => Arc::new(RamFile {
                ino: self.shared.allocate_ino(),
                shared: self.shared.clone(),
                data: Mutex::new(
                    Arc::try_new(FileSnapshot::empty(&self.shared)).map_err(|_| Errno::ENOSPC)?,
                ),
                mtime_ns: AtomicU64::new(mtime_ns),
                permissions: Mutex::new(permissions),
            }),
            InodeKind::Directory => {
                RamDir::new(&self.shared, self.this.clone(), permissions, mtime_ns)
            }
            // Device nodes live in devfs.
            InodeKind::CharDevice
            | InodeKind::BlockDevice
            | InodeKind::Symlink
            | InodeKind::Socket
            | InodeKind::Pipe => {
                return Err(Errno::EINVAL);
            }
        };
        entries.insert(name.to_string(), inode.clone());
        self.mtime_ns.store(mtime_ns, Ordering::Relaxed);
        Ok(inode)
    }

    fn symlink(
        &self,
        name: &str,
        target: &str,
        permissions: Permissions,
    ) -> FsResult<Arc<dyn Inode>> {
        check_name(name)?;
        let mut entries = self.entries.lock();
        if entries.contains_key(name) {
            return Err(Errno::EEXIST);
        }
        let mtime_ns = self.shared.mtime_now();
        let inode: Arc<dyn Inode> = Arc::new(RamSymlink {
            ino: self.shared.allocate_ino(),
            fs_id: self.shared.fs_id,
            target: target.to_string(),
            permissions: Mutex::new(permissions),
            mtime_ns,
        });
        entries.insert(name.to_string(), inode.clone());
        self.mtime_ns.store(mtime_ns, Ordering::Relaxed);
        Ok(inode)
    }

    fn unlink(&self, name: &str) -> FsResult<()> {
        let mut entries = self.entries.lock();
        match entries.get(name) {
            None => Err(Errno::ENOENT),
            Some(entry) if entry.kind() == InodeKind::Directory => Err(Errno::EISDIR),
            Some(_) => {
                // Open files keep their own reference until closed.
                entries.remove(name);
                self.mtime_ns
                    .store(self.shared.mtime_now(), Ordering::Relaxed);
                Ok(())
            }
        }
    }

    fn rmdir(&self, name: &str) -> FsResult<()> {
        let mut entries = self.entries.lock();
        let entry = entries.get(name).ok_or(Errno::ENOENT)?;
        let directory = entry
            .as_any()
            .downcast_ref::<RamDir>()
            .ok_or(Errno::ENOTDIR)?;
        // Hold the child's map across the check and the removal so nothing
        // can be created in it in between.
        let children = directory.entries.lock();
        if !children.is_empty() {
            return Err(Errno::ENOTEMPTY);
        }
        directory.dead.store(true, Ordering::Release);
        drop(children);
        entries.remove(name);
        self.mtime_ns
            .store(self.shared.mtime_now(), Ordering::Relaxed);
        Ok(())
    }

    fn rename(&self, old: &str, new_dir: &Arc<dyn Inode>, new: &str) -> FsResult<()> {
        check_name(new)?;
        let target_dir = new_dir
            .as_any()
            .downcast_ref::<RamDir>()
            .ok_or(Errno::EXDEV)?;
        if target_dir.shared.fs_id != self.shared.fs_id {
            return Err(Errno::EXDEV);
        }
        let same_dir = target_dir.ino == self.ino;
        let _rename = self.shared.rename_lock.lock();
        if same_dir && old == new {
            return self.lookup(old).map(|_| ());
        }
        if target_dir.is_dead() {
            return Err(Errno::ENOENT);
        }
        // A directory cannot move into itself or below itself. Ancestry is
        // stable while the rename lock is held.
        let source = self.lookup(old)?;
        if let Some(moved) = source.as_any().downcast_ref::<RamDir>()
            && target_dir.is_within(moved.ino)
        {
            return Err(Errno::EINVAL);
        }
        let source_first = if target_dir.is_within(self.ino) {
            true
        } else if self.is_within(target_dir.ino) {
            false
        } else {
            self.ino < target_dir.ino
        };
        let (mut source_entries, mut target_entries) = if same_dir {
            (self.entries.lock(), None)
        } else if source_first {
            let source_entries = self.entries.lock();
            (source_entries, Some(target_dir.entries.lock()))
        } else {
            let target_entries = target_dir.entries.lock();
            (self.entries.lock(), Some(target_entries))
        };
        let source = source_entries.get(old).cloned().ok_or(Errno::ENOENT)?;
        let targets = target_entries.as_deref_mut().unwrap_or(&mut source_entries);
        if let Some(existing) = targets.get(new) {
            match (source.kind(), existing.kind()) {
                (InodeKind::Directory, InodeKind::Directory) => {
                    // The replaced directory must be empty, and stays empty:
                    // it is marked dead while its map is locked.
                    if let Some(existing_dir) = existing.as_any().downcast_ref::<RamDir>() {
                        // Replacing the source's own directory (`/a/b` onto
                        // `/a`): it holds the source, so it is not empty, and
                        // its map is already locked here.
                        if existing_dir.ino == self.ino {
                            return Err(Errno::ENOTEMPTY);
                        }
                        let children = existing_dir.entries.lock();
                        if !children.is_empty() {
                            return Err(Errno::ENOTEMPTY);
                        }
                        existing_dir.dead.store(true, Ordering::Release);
                    }
                }
                (InodeKind::Directory, _) => return Err(Errno::ENOTDIR),
                (_, InodeKind::Directory) => return Err(Errno::EISDIR),
                _ => {}
            }
        }
        targets.insert(new.to_string(), source.clone());
        source_entries.remove(old);
        if let Some(moved) = source.as_any().downcast_ref::<RamDir>() {
            *moved.parent.lock() = target_dir.this.clone();
        }
        let mtime_ns = self.shared.mtime_now();
        self.mtime_ns.store(mtime_ns, Ordering::Relaxed);
        target_dir.mtime_ns.store(mtime_ns, Ordering::Relaxed);
        Ok(())
    }

    fn cacheable_lookups(&self) -> bool {
        true
    }

    fn set_times(&self, _atime_ns: Option<u64>, mtime_ns: Option<u64>) -> FsResult<()> {
        if let Some(m) = mtime_ns {
            self.mtime_ns.store(m, Ordering::Relaxed);
        }
        Ok(())
    }

    fn entries(&self) -> FsResult<Vec<DirEntry>> {
        Ok(self
            .entries
            .lock()
            .iter()
            .map(|(name, inode)| {
                let stat = inode.stat();
                DirEntry {
                    name: name.clone(),
                    ino: stat.ino,
                    kind: stat.kind,
                }
            })
            .collect())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct RamSymlink {
    ino: u64,
    fs_id: u64,
    target: String,
    permissions: Mutex<Permissions>,
    mtime_ns: u64,
}

impl Inode for RamSymlink {
    fn stat(&self) -> Stat {
        Stat {
            ino: self.ino,
            fs_id: self.fs_id,
            kind: InodeKind::Symlink,
            size: self.target.len() as u64,
            nlink: 1,
            mtime_ns: self.mtime_ns,
            permissions: self.permissions(),
        }
    }

    fn permissions(&self) -> Permissions {
        *self.permissions.lock()
    }

    fn kind(&self) -> InodeKind {
        InodeKind::Symlink
    }

    fn readlink(&self) -> FsResult<String> {
        Ok(self.target.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
