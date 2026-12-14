//! Open files and per-process file-descriptor tables.

use super::errno::{Errno, FsResult};
use super::inode::Inode;
#[cfg(host_model)]
use super::lock::Mutex as DescriptorLock;
use super::lock::{Mutex, SleepMutex};
#[cfg(not(host_model))]
use crate::sync::IrqSpinMutex as DescriptorLock;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

/// `open` flags, with Linux's meaning (not its bit values: those are
/// translated at the syscall boundary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenFlags(u32);

impl OpenFlags {
    pub(crate) const NONE: Self = Self(0);
    pub const READ: Self = Self(1 << 0);
    pub const WRITE: Self = Self(1 << 1);
    pub const READ_WRITE: Self = Self(Self::READ.0 | Self::WRITE.0);
    /// Create the file if it does not exist.
    pub const CREATE: Self = Self(1 << 2);
    /// With `CREATE`: fail with `EEXIST` if it exists.
    pub const EXCL: Self = Self(1 << 3);
    /// Truncate a regular file opened for writing.
    pub const TRUNC: Self = Self(1 << 4);
    /// Every write goes to the current end of file.
    pub const APPEND: Self = Self(1 << 5);
    /// Fail with `ENOTDIR` unless the path is a directory.
    pub const DIRECTORY: Self = Self(1 << 6);
    pub const NONBLOCK: Self = Self(1 << 7);
    pub const CLOEXEC: Self = Self(1 << 8);
    /// Do not follow a trailing symbolic link (`O_NOFOLLOW`).
    pub const NOFOLLOW: Self = Self(1 << 9);

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl core::ops::BitOr for OpenFlags {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whence {
    Set,
    Current,
    End,
}

/// A file descriptor number.
pub type Fd = u32;

/// Lightweight per-open-file sequential read-ahead detector.
struct ReadAheadState {
    last_page: u64,
    window: u32,
    prefetched_until: u64,
}

impl ReadAheadState {
    const fn new() -> Self {
        Self {
            last_page: u64::MAX,
            window: 0,
            prefetched_until: 0,
        }
    }

    /// Record a read starting at `page`. Returns `Some((start_page, count))`
    /// when a sequential read-ahead batch should be prefetched.
    fn advance(&mut self, page: u64) -> Option<(u64, u32)> {
        const MAX_WINDOW: u32 = 32; // 128 KiB
        if self.last_page != u64::MAX && page == self.last_page.wrapping_add(1) {
            self.window = if self.window == 0 {
                4
            } else {
                (self.window * 2).min(MAX_WINDOW)
            };
        } else if page != self.last_page {
            self.window = 0;
            self.prefetched_until = 0;
        }
        self.last_page = page;
        if self.window == 0 {
            return None;
        }
        let trigger = page.saturating_add(u64::from(self.window / 2));
        if trigger >= self.prefetched_until {
            let start = self.prefetched_until.max(page + 1);
            let end = page.saturating_add(u64::from(self.window) + 1);
            if end > start {
                return Some((start, (end - start) as u32));
            }
        }
        None
    }

    fn note_prefetched(&mut self, end_page: u64) {
        if end_page > self.prefetched_until {
            self.prefetched_until = end_page;
        }
    }
}

/// An open file description: shared by every descriptor that refers to it
/// (after `dup` or `fork`), so they also share the offset, as in POSIX.
pub struct OpenFile {
    pub inode: Arc<dyn Inode>,
    node: Option<Arc<dyn Inode>>,
    pub flags: OpenFlags,
    status: AtomicU32,
    /// Normalized absolute path at open time (used for `*at` dirfd resolution).
    pub path: Option<String>,
    /// Held for the whole read or write, so concurrent users of one open
    /// file see whole, sequential transfers. Uses `SleepMutex` so disk I/O
    /// never holds a spinlock.
    pub offset: SleepMutex<u64>,
    readahead: Mutex<ReadAheadState>,
}

impl OpenFile {
    pub fn new(inode: Arc<dyn Inode>, flags: OpenFlags) -> Arc<Self> {
        Self::from_open(inode, None, flags, None)
    }

    /// Fallible metadata allocation for bounded kernel crypto sessions.
    #[cfg(feature = "crypto-user-api")]
    pub fn try_new(inode: Arc<dyn Inode>, flags: OpenFlags) -> FsResult<Arc<Self>> {
        Arc::try_new(Self {
            inode,
            node: None,
            flags,
            status: AtomicU32::new(flags.0 & (OpenFlags::NONBLOCK | OpenFlags::APPEND).0),
            path: None,
            offset: SleepMutex::new(0),
            readahead: Mutex::new(ReadAheadState::new()),
        })
        .map_err(|_| Errno::ENOMEM)
    }

    pub(super) fn from_open(
        node: Arc<dyn Inode>,
        session: Option<Arc<dyn Inode>>,
        flags: OpenFlags,
        path: Option<String>,
    ) -> Arc<Self> {
        let (inode, node) = match session {
            Some(inode) => (inode, Some(node)),
            None => (node, None),
        };
        Arc::new(Self {
            inode,
            node,
            flags,
            status: AtomicU32::new(flags.0 & (OpenFlags::NONBLOCK | OpenFlags::APPEND).0),
            path,
            offset: SleepMutex::new(0),
            readahead: Mutex::new(ReadAheadState::new()),
        })
    }

    pub(super) fn advance_readahead(&self, page: u64) -> Option<(u64, u32)> {
        self.readahead.lock().advance(page)
    }

    pub(super) fn note_readahead(&self, end_page: u64) {
        self.readahead.lock().note_prefetched(end_page);
    }

    pub fn nonblocking(&self) -> bool {
        self.status_flags().contains(OpenFlags::NONBLOCK)
    }

    pub fn status_flags(&self) -> OpenFlags {
        OpenFlags(self.status.load(Ordering::Relaxed))
    }

    pub fn set_status_flags(&self, nonblocking: bool, append: bool) -> FsResult<()> {
        if nonblocking != self.nonblocking() && !self.inode.supports_nonblocking() {
            return Err(Errno::EOPNOTSUPP);
        }
        let flags = (u32::from(nonblocking) * OpenFlags::NONBLOCK.0)
            | (u32::from(append) * OpenFlags::APPEND.0);
        self.status.store(flags, Ordering::Relaxed);
        Ok(())
    }

    pub(super) fn stat(&self) -> super::Stat {
        let mut stat = self.inode.stat();
        if let Some(node) = &self.node {
            stat.permissions = node.permissions();
        }
        stat
    }
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        super::event_fds::flock_release_owner(self as *const Self as usize);
    }
}

/// Most descriptors a process may hold open.
pub const MAX_FDS: usize = 256;

#[derive(Clone)]
struct Descriptor {
    file: Arc<OpenFile>,
    close_on_exec: bool,
}

pub struct FileTable {
    slots: DescriptorLock<Vec<Option<Descriptor>>>,
}

impl Default for FileTable {
    fn default() -> Self {
        Self::new()
    }
}

impl FileTable {
    pub const fn new() -> Self {
        Self {
            slots: DescriptorLock::new(Vec::new()),
        }
    }

    /// Install `file` at the lowest free descriptor.
    pub fn insert(&self, file: Arc<OpenFile>) -> FsResult<Fd> {
        let close_on_exec = file.flags.contains(OpenFlags::CLOEXEC);
        self.insert_descriptor(Descriptor {
            file,
            close_on_exec,
        })
    }

    pub(crate) fn insert_pair(&self, files: [Arc<OpenFile>; 2]) -> FsResult<[Fd; 2]> {
        let mut slots = self.slots.lock();
        let mut free = (0..MAX_FDS).filter(|&i| slots.get(i).is_none_or(Option::is_none));
        let first = free.next().ok_or(Errno::EMFILE)?;
        let second = free.next().ok_or(Errno::EMFILE)?;
        if second >= slots.len() {
            slots.resize(second + 1, None);
        }
        for (index, file) in [first, second].into_iter().zip(files) {
            let close_on_exec = file.flags.contains(OpenFlags::CLOEXEC);
            slots[index] = Some(Descriptor {
                file,
                close_on_exec,
            });
        }
        Ok([first as Fd, second as Fd])
    }

    #[cfg(not(host_model))]
    pub(crate) fn receive_descriptors(
        &self,
        files: &[Arc<OpenFile>],
        close_on_exec: bool,
        publish: impl FnOnce(&[Fd]) -> FsResult<()>,
    ) -> FsResult<()> {
        if files.len() > 32 {
            return Err(Errno::EINVAL);
        }
        let mut slots = self.slots.lock();
        let mut free = (0..MAX_FDS).filter(|&index| slots.get(index).is_none_or(Option::is_none));
        let mut selected = [0; 32];
        for entry in &mut selected[..files.len()] {
            *entry = free.next().ok_or(Errno::EMFILE)? as Fd;
        }
        let selected = &selected[..files.len()];
        if let Some(&last) = selected.last() {
            let required = last as usize + 1;
            let additional = required.saturating_sub(slots.len());
            slots.try_reserve(additional).map_err(|_| Errno::ENOMEM)?;
        }
        publish(selected)?;
        if let Some(&last) = selected.last()
            && last as usize >= slots.len()
        {
            slots.resize(last as usize + 1, None);
        }
        for (&index, file) in selected.iter().zip(files) {
            slots[index as usize] = Some(Descriptor {
                file: file.clone(),
                close_on_exec,
            });
        }
        Ok(())
    }

    fn insert_descriptor(&self, descriptor: Descriptor) -> FsResult<Fd> {
        self.insert_descriptor_from(descriptor, 0)
    }

    fn insert_descriptor_from(&self, descriptor: Descriptor, minimum: usize) -> FsResult<Fd> {
        if minimum >= MAX_FDS {
            return Err(Errno::EINVAL);
        }
        let mut slots = self.slots.lock();
        let index = (minimum..MAX_FDS)
            .find(|&index| slots.get(index).is_none_or(Option::is_none))
            .ok_or(Errno::EMFILE)?;
        if index >= slots.len() {
            slots.resize(index + 1, None);
        }
        slots[index] = Some(descriptor);
        Ok(index as Fd)
    }

    /// Count distinct matching inodes and install atomically with the quota check.
    /// Duplicate/inherited descriptors refer to the same session, not a new one.
    #[cfg(feature = "crypto-user-api")]
    pub fn insert_limited(
        &self,
        file: Arc<OpenFile>,
        limit: usize,
        matches: impl Fn(&dyn Inode) -> bool,
    ) -> FsResult<Fd> {
        let mut slots = self.slots.lock();
        let mut count = 0;
        for (i, entry) in slots.iter().enumerate() {
            let Some(entry) = entry else {
                continue;
            };
            if matches(&*entry.file.inode)
                && !slots[..i]
                    .iter()
                    .flatten()
                    .any(|previous| Arc::ptr_eq(&previous.file.inode, &entry.file.inode))
            {
                count += 1;
            }
        }
        if count >= limit {
            return Err(Errno::EMFILE);
        }
        let index = slots
            .iter()
            .position(Option::is_none)
            .unwrap_or(slots.len());
        if index >= MAX_FDS {
            return Err(Errno::EMFILE);
        }
        if index == slots.len() {
            slots.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            slots.push(None);
        }
        slots[index] = Some(Descriptor {
            close_on_exec: file.flags.contains(OpenFlags::CLOEXEC),
            file,
        });
        Ok(index as Fd)
    }

    pub fn get(&self, fd: Fd) -> FsResult<Arc<OpenFile>> {
        self.slots
            .lock()
            .get(fd as usize)
            .and_then(Option::as_ref)
            .map(|entry| entry.file.clone())
            .ok_or(Errno::EBADF)
    }

    pub fn remove(&self, fd: Fd) -> FsResult<Arc<OpenFile>> {
        let mut slots = self.slots.lock();
        let file = slots
            .get_mut(fd as usize)
            .and_then(Option::take)
            .ok_or(Errno::EBADF)?;
        while slots.last().is_some_and(Option::is_none) {
            slots.pop();
        }
        Ok(file.file)
    }

    pub fn close_range(&self, first: Fd, last: Fd) -> FsResult<()> {
        if first > last {
            return Err(Errno::EINVAL);
        }
        // Close device sessions outside the table lock.
        let removed: Vec<_> = {
            let mut slots = self.slots.lock();
            let end = (last as usize).saturating_add(1).min(slots.len());
            let start = (first as usize).min(end);
            let removed = slots[start..end]
                .iter_mut()
                .filter_map(Option::take)
                .collect();
            while slots.last().is_some_and(Option::is_none) {
                slots.pop();
            }
            removed
        };
        drop(removed);
        Ok(())
    }

    pub fn close_on_exec(&self, fd: Fd) -> FsResult<bool> {
        self.slots
            .lock()
            .get(fd as usize)
            .and_then(Option::as_ref)
            .map(|entry| entry.close_on_exec)
            .ok_or(Errno::EBADF)
    }

    pub fn set_close_on_exec(&self, fd: Fd, enabled: bool) -> FsResult<()> {
        let mut slots = self.slots.lock();
        let entry = slots
            .get_mut(fd as usize)
            .and_then(Option::as_mut)
            .ok_or(Errno::EBADF)?;
        entry.close_on_exec = enabled;
        Ok(())
    }

    pub fn close_exec_descriptors(&self) {
        let removed: Vec<_> = {
            let mut slots = self.slots.lock();
            let removed = slots
                .iter_mut()
                .filter(|slot| slot.as_ref().is_some_and(|entry| entry.close_on_exec))
                .filter_map(Option::take)
                .collect();
            while slots.last().is_some_and(Option::is_none) {
                slots.pop();
            }
            removed
        };
        drop(removed);
    }

    pub fn open_count(&self) -> usize {
        self.slots.lock().iter().flatten().count()
    }

    /// `dup`: another descriptor (the lowest free one) for the same open
    /// file, sharing its offset.
    pub fn dup(&self, fd: Fd) -> FsResult<Fd> {
        self.dup_from(fd, 0)
    }

    pub(crate) fn dup_from(&self, fd: Fd, minimum: usize) -> FsResult<Fd> {
        let file = self.get(fd)?;
        self.insert_descriptor_from(
            Descriptor {
                file,
                close_on_exec: false,
            },
            minimum,
        )
    }

    pub(crate) fn dup_from_cloexec(&self, fd: Fd, minimum: usize) -> FsResult<Fd> {
        let file = self.get(fd)?;
        self.insert_descriptor_from(
            Descriptor {
                file,
                close_on_exec: true,
            },
            minimum,
        )
    }

    /// `dup2`: make `new` refer to the same open file as `old`, closing
    /// whatever `new` referred to. `dup2(fd, fd)` only checks `fd`.
    pub fn dup2(&self, old: Fd, new: Fd) -> FsResult<Fd> {
        let file = self.get(old)?;
        if old == new {
            return Ok(new);
        }
        let index = new as usize;
        if index >= MAX_FDS {
            return Err(Errno::EBADF);
        }
        let mut slots = self.slots.lock();
        if slots.len() <= index {
            slots.resize(index + 1, None);
        }
        // The previous file (if any) is dropped after the lock is released.
        let previous = slots[index].replace(Descriptor {
            file,
            close_on_exec: false,
        });
        drop(slots);
        drop(previous);
        Ok(new)
    }

    /// The child's table after `fork`: the same open files at the same
    /// descriptors, sharing offsets with the parent's (POSIX).
    pub fn fork(&self) -> Self {
        Self {
            slots: DescriptorLock::new(self.slots.lock().clone()),
        }
    }
}

impl core::fmt::Debug for FileTable {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "FileTable({} open)", self.open_count())
    }
}
