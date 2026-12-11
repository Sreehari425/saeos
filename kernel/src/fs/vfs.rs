//! Path resolution, mounts, and the syscall-shaped file API.
//!
//! Paths are resolved from `/` (relative paths too: every task's working
//! directory is `/` until userspace adds `chdir`). `.` is skipped and `..`
//! moves to the parent, never above `/`, crossing back out of mounts. A
//! filesystem mounted on a path replaces that directory.
//!
//! The operations mirror their Linux system calls, including which errno
//! each failure returns, so the syscall layer can be a thin wrapper.

use super::credentials::{Credentials, EXECUTE, Permissions, READ, WRITE};
use super::errno::{Errno, FsResult};
use super::file::{Fd, FileTable, OpenFile, OpenFlags, Whence};
use super::inode::{DirEntry, FileSystem, Inode, InodeKind, NAME_MAX, Stat};
use super::lock::Mutex;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

struct Mount {
    /// Normalized absolute path ("/" or "/dev").
    path: String,
    root: Arc<dyn Inode>,
    filesystem: Arc<dyn FileSystem>,
}

pub struct Vfs {
    mounts: Mutex<Vec<Mount>>,
}

impl Default for Vfs {
    fn default() -> Self {
        Self::new()
    }
}

/// A directory plus the final name of a path, for operations that create or
/// remove an entry.
struct Parent {
    directory: Arc<dyn Inode>,
    name: String,
    /// Normalized path of the entry itself.
    path: String,
}

fn join(parent: &str, name: &str) -> String {
    if parent == "/" {
        let mut path = String::from("/");
        path.push_str(name);
        path
    } else {
        let mut path = String::from(parent);
        path.push('/');
        path.push_str(name);
        path
    }
}

impl Vfs {
    pub const fn new() -> Self {
        Self {
            mounts: Mutex::new(Vec::new()),
        }
    }

    /// Mount `filesystem` at `path`. The first mount must be `/`; later
    /// mount points must be existing directories.
    pub fn mount(&self, path: &str, filesystem: Arc<dyn FileSystem>) -> FsResult<()> {
        let normalized = if self.mounts.lock().is_empty() {
            if path != "/" {
                return Err(Errno::ENOENT);
            }
            String::from("/")
        } else {
            let (inode, normalized) = self.walk(path, &Credentials::ROOT)?;
            if inode.kind() != InodeKind::Directory {
                return Err(Errno::ENOTDIR);
            }
            normalized
        };
        let mut mounts = self.mounts.lock();
        if mounts.iter().any(|mount| mount.path == normalized) {
            return Err(Errno::EBUSY);
        }
        let root = filesystem.root();
        mounts.push(Mount {
            path: normalized,
            root,
            filesystem,
        });
        Ok(())
    }

    /// `(mount path, filesystem name, read-only)` for every mount.
    pub fn mounts(&self) -> Vec<(String, &'static str, bool)> {
        self.mounts
            .lock()
            .iter()
            .map(|mount| {
                (
                    mount.path.clone(),
                    mount.filesystem.name(),
                    mount.filesystem.is_read_only(),
                )
            })
            .collect()
    }

    fn mounted_root(&self, path: &str) -> Option<Arc<dyn Inode>> {
        self.mounts
            .lock()
            .iter()
            .find(|mount| mount.path == path)
            .map(|mount| mount.root.clone())
    }

    fn is_mount_point(&self, path: &str) -> bool {
        self.mounts.lock().iter().any(|mount| mount.path == path)
    }

    /// Resolve a user-supplied `path`; empty paths do not exist (Linux).
    fn walk(&self, path: &str, credentials: &Credentials) -> FsResult<(Arc<dyn Inode>, String)> {
        if path.is_empty() {
            return Err(Errno::ENOENT);
        }
        self.walk_from_root(path, credentials)
    }

    /// Resolve `path` to an inode and its normalized path; "" is `/`.
    fn walk_from_root(
        &self,
        path: &str,
        credentials: &Credentials,
    ) -> FsResult<(Arc<dyn Inode>, String)> {
        let root = self.mounted_root("/").ok_or(Errno::ENOENT)?;
        let mut stack: Vec<(String, Arc<dyn Inode>)> = alloc::vec![(String::from("/"), root)];
        for component in path.split('/') {
            if component.is_empty() {
                continue;
            }
            let (current_path, current) = stack.last().expect("walk stack is never empty");
            if current.kind() != InodeKind::Directory {
                return Err(Errno::ENOTDIR);
            }
            current.permissions().check(credentials, EXECUTE)?;
            match component {
                "." => {}
                ".." => {
                    if stack.len() > 1 {
                        stack.pop();
                    }
                }
                name => {
                    if name.len() > NAME_MAX {
                        return Err(Errno::ENAMETOOLONG);
                    }
                    let child_path = join(current_path, name);
                    let child = match self.mounted_root(&child_path) {
                        Some(mounted) => {
                            // The mount point must still exist underneath.
                            current.lookup(name)?;
                            mounted
                        }
                        None => current.lookup(name)?,
                    };
                    stack.push((child_path, child));
                }
            }
        }
        let (normalized, inode) = stack.pop().expect("walk stack is never empty");
        if path.ends_with('/') {
            if inode.kind() != InodeKind::Directory {
                return Err(Errno::ENOTDIR);
            }
            inode.permissions().check(credentials, EXECUTE)?;
        }
        Ok((inode, normalized))
    }

    /// Resolve all but the last component. Paths that end in `.`, `..`, or
    /// name `/` itself have no entry to create or remove: `EINVAL`, or
    /// `EBUSY` for the root.
    fn parent(&self, path: &str, credentials: &Credentials) -> FsResult<Parent> {
        if path.is_empty() {
            return Err(Errno::ENOENT);
        }
        let trimmed = path.trim_end_matches('/');
        let (directory_path, name) = match trimmed.rfind('/') {
            Some(index) => (&trimmed[..index], &trimmed[index + 1..]),
            None => ("", trimmed),
        };
        if name.is_empty() {
            return Err(Errno::EBUSY);
        }
        if name == "." || name == ".." {
            return Err(Errno::EINVAL);
        }
        if name.len() > NAME_MAX {
            return Err(Errno::ENAMETOOLONG);
        }
        let (directory, directory_normalized) = self.walk_from_root(directory_path, credentials)?;
        if directory.kind() != InodeKind::Directory {
            return Err(Errno::ENOTDIR);
        }
        directory
            .permissions()
            .check(credentials, WRITE | EXECUTE)?;
        Ok(Parent {
            path: join(&directory_normalized, name),
            directory,
            name: name.to_string(),
        })
    }

    pub fn stat(&self, path: &str) -> FsResult<Stat> {
        self.stat_as(path, &Credentials::ROOT)
    }

    pub fn stat_as(&self, path: &str, credentials: &Credentials) -> FsResult<Stat> {
        self.walk(path, credentials).map(|(inode, _)| inode.stat())
    }

    pub fn access(&self, path: &str, mode: u16, credentials: &Credentials) -> FsResult<()> {
        let (inode, _) = self.walk(path, credentials)?;
        let permissions = inode.permissions();
        if credentials.uid == 0
            && mode & EXECUTE != 0
            && inode.kind() != InodeKind::Directory
            && permissions.mode & 0o111 == 0
        {
            return Err(Errno::EACCES);
        }
        permissions.check(credentials, mode)
    }

    pub fn chdir(&self, path: &str, credentials: &Credentials) -> FsResult<String> {
        let (inode, normalized) = self.walk(path, credentials)?;
        if inode.kind() != InodeKind::Directory {
            return Err(Errno::ENOTDIR);
        }
        inode.permissions().check(credentials, EXECUTE)?;
        Ok(normalized)
    }

    pub fn chmod(&self, path: &str, mode: u16, credentials: &Credentials) -> FsResult<()> {
        let (inode, _) = self.walk(path, credentials)?;
        Self::chmod_inode(&*inode, mode, credentials)
    }

    pub fn fchmod(
        &self,
        files: &FileTable,
        fd: Fd,
        mode: u16,
        credentials: &Credentials,
    ) -> FsResult<()> {
        let file = files.get(fd)?;
        Self::chmod_inode(&*file.inode, mode, credentials)
    }

    fn chmod_inode(inode: &dyn Inode, mode: u16, credentials: &Credentials) -> FsResult<()> {
        inode.update_permissions(&|permissions| {
            if credentials.uid != 0 && credentials.uid != permissions.uid {
                return Err(Errno::EPERM);
            }
            permissions.mode = mode & 0o777;
            Ok(())
        })
    }

    pub fn chown(
        &self,
        path: &str,
        uid: Option<u32>,
        gid: Option<u32>,
        credentials: &Credentials,
    ) -> FsResult<()> {
        if credentials.uid != 0 {
            return Err(Errno::EPERM);
        }
        let (inode, _) = self.walk(path, credentials)?;
        inode.update_permissions(&|permissions| {
            if let Some(uid) = uid {
                permissions.uid = uid;
            }
            if let Some(gid) = gid {
                permissions.gid = gid;
            }
            Ok(())
        })
    }

    pub fn open(&self, files: &FileTable, path: &str, flags: OpenFlags) -> FsResult<Fd> {
        self.open_as(files, path, flags, 0o644, &Credentials::ROOT)
    }

    pub fn open_as(
        &self,
        files: &FileTable,
        path: &str,
        flags: OpenFlags,
        mode: u16,
        credentials: &Credentials,
    ) -> FsResult<Fd> {
        if !flags.contains(OpenFlags::READ) && !flags.contains(OpenFlags::WRITE) {
            return Err(Errno::EINVAL);
        }
        let (inode, created) = match self.walk(path, credentials) {
            Ok((inode, _)) => {
                if flags.contains(OpenFlags::CREATE | OpenFlags::EXCL) {
                    return Err(Errno::EEXIST);
                }
                (inode, false)
            }
            Err(Errno::ENOENT) if flags.contains(OpenFlags::CREATE) => {
                if path.ends_with('/') {
                    return Err(Errno::EISDIR);
                }
                let parent = self.parent(path, credentials)?;
                let permissions = Permissions::new(credentials.uid, credentials.gid, mode);
                match parent
                    .directory
                    .create(&parent.name, InodeKind::File, permissions)
                {
                    Ok(inode) => (inode, true),
                    // Lost a race with another creator.
                    Err(Errno::EEXIST) if !flags.contains(OpenFlags::EXCL) => {
                        (parent.directory.lookup(&parent.name)?, false)
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        };
        if !created {
            let mut requested = 0;
            if flags.contains(OpenFlags::READ) {
                requested |= READ;
            }
            if flags.contains(OpenFlags::WRITE) {
                requested |= WRITE;
            }
            inode.permissions().check(credentials, requested)?;
        }
        match inode.kind() {
            InodeKind::Directory => {
                if flags.contains(OpenFlags::WRITE) || flags.contains(OpenFlags::TRUNC) {
                    return Err(Errno::EISDIR);
                }
            }
            _ if flags.contains(OpenFlags::DIRECTORY) => return Err(Errno::ENOTDIR),
            InodeKind::File => {
                if flags.contains(OpenFlags::TRUNC) && flags.contains(OpenFlags::WRITE) {
                    inode.truncate(0)?;
                }
            }
            InodeKind::CharDevice => {}
            InodeKind::Socket | InodeKind::Pipe => return Err(Errno::EOPNOTSUPP),
        }
        let session = inode.open(flags, credentials)?;
        files.insert(OpenFile::from_open(inode, session, flags))
    }

    pub fn close(&self, files: &FileTable, fd: Fd) -> FsResult<()> {
        files.remove(fd).map(|_| ())
    }

    pub fn read(&self, files: &FileTable, fd: Fd, buf: &mut [u8]) -> FsResult<usize> {
        let file = files.get(fd)?;
        if !file.flags.contains(OpenFlags::READ) {
            return Err(Errno::EBADF);
        }
        if file.inode.kind() == InodeKind::Directory {
            return Err(Errno::EISDIR);
        }
        if file.inode.is_stream() {
            // A blocking stream read must leave writes through duplicate
            // descriptors free to run, including terminal stdin and stdout.
            return file.inode.read_stream(buf, file.nonblocking());
        }
        let mut offset = file.offset.lock();
        let count = file.inode.read_at(*offset, buf)?;
        *offset += count as u64;
        Ok(count)
    }

    pub fn write(&self, files: &FileTable, fd: Fd, buf: &[u8]) -> FsResult<usize> {
        self.write_as(files, fd, buf, &Credentials::ROOT)
    }

    pub fn write_as(
        &self,
        files: &FileTable,
        fd: Fd,
        buf: &[u8],
        credentials: &Credentials,
    ) -> FsResult<usize> {
        let file = files.get(fd)?;
        if !file.flags.contains(OpenFlags::WRITE) {
            return Err(Errno::EBADF);
        }
        if file.inode.kind() == InodeKind::Socket || file.inode.is_stream() {
            return file.inode.write_stream(buf, file.nonblocking());
        }
        let mut offset = file.offset.lock();
        if file.status_flags().contains(OpenFlags::APPEND) {
            *offset = file.inode.stat().size;
        }
        let count = file.inode.write_at_as(*offset, buf, credentials)?;
        *offset += count as u64;
        Ok(count)
    }

    /// Positional read that leaves the file offset alone (`pread`).
    pub fn read_at(
        &self,
        files: &FileTable,
        fd: Fd,
        offset: u64,
        buf: &mut [u8],
    ) -> FsResult<usize> {
        let file = files.get(fd)?;
        if !file.flags.contains(OpenFlags::READ) {
            return Err(Errno::EBADF);
        }
        match file.inode.kind() {
            InodeKind::Directory => Err(Errno::EISDIR),
            InodeKind::CharDevice | InodeKind::Socket | InodeKind::Pipe => Err(Errno::ESPIPE),
            InodeKind::File => file.inode.read_at(offset, buf),
        }
    }

    pub fn write_at(
        &self,
        files: &FileTable,
        fd: Fd,
        offset: u64,
        buf: &[u8],
        credentials: &Credentials,
    ) -> FsResult<usize> {
        let file = files.get(fd)?;
        if !file.flags.contains(OpenFlags::WRITE) {
            return Err(Errno::EBADF);
        }
        match file.inode.kind() {
            InodeKind::Directory => Err(Errno::EISDIR),
            InodeKind::CharDevice | InodeKind::Socket | InodeKind::Pipe => Err(Errno::ESPIPE),
            InodeKind::File => file.inode.write_at_as(offset, buf, credentials),
        }
    }

    pub fn lseek(&self, files: &FileTable, fd: Fd, offset: i64, whence: Whence) -> FsResult<u64> {
        let file = files.get(fd)?;
        if !file.inode.seekable() {
            return Err(Errno::ESPIPE);
        }
        let mut position = file.offset.lock();
        let base = match whence {
            Whence::Set => 0,
            Whence::Current => *position as i64,
            Whence::End => file.inode.stat().size as i64,
        };
        let target = base.checked_add(offset).ok_or(Errno::EINVAL)?;
        if target < 0 {
            return Err(Errno::EINVAL);
        }
        *position = target as u64;
        Ok(*position)
    }

    pub fn fstat(&self, files: &FileTable, fd: Fd) -> FsResult<Stat> {
        Ok(files.get(fd)?.stat())
    }

    pub fn ftruncate(&self, files: &FileTable, fd: Fd, size: u64) -> FsResult<()> {
        let file = files.get(fd)?;
        if !file.flags.contains(OpenFlags::WRITE) {
            return Err(Errno::EBADF);
        }
        match file.inode.kind() {
            InodeKind::Directory => Err(Errno::EISDIR),
            InodeKind::CharDevice | InodeKind::Socket | InodeKind::Pipe => Err(Errno::EINVAL),
            InodeKind::File => file.inode.truncate(size),
        }
    }

    /// The directory's entries from the current position on; advances the
    /// position past them (`getdents`). `.` and `..` are not listed.
    pub fn readdir(&self, files: &FileTable, fd: Fd) -> FsResult<Vec<DirEntry>> {
        let file = files.get(fd)?;
        if file.inode.kind() != InodeKind::Directory {
            return Err(Errno::ENOTDIR);
        }
        let mut position = file.offset.lock();
        let entries = file.inode.entries()?;
        let remaining: Vec<DirEntry> = entries.into_iter().skip(*position as usize).collect();
        *position += remaining.len() as u64;
        Ok(remaining)
    }

    /// Like [`Self::readdir`], but offers entries one at a time, with each
    /// entry's position, and advances only past those `take` accepts. The
    /// first entry it refuses (say, because a `getdents` buffer is full)
    /// stays next.
    pub fn readdir_with(
        &self,
        files: &FileTable,
        fd: Fd,
        mut take: impl FnMut(u64, &DirEntry) -> bool,
    ) -> FsResult<()> {
        let file = files.get(fd)?;
        if file.inode.kind() != InodeKind::Directory {
            return Err(Errno::ENOTDIR);
        }
        let mut position = file.offset.lock();
        for entry in file.inode.entries()?.iter().skip(*position as usize) {
            if !take(*position, entry) {
                break;
            }
            *position += 1;
        }
        Ok(())
    }

    pub fn mkdir(&self, path: &str) -> FsResult<()> {
        self.mkdir_as(path, 0o755, &Credentials::ROOT)
    }

    pub fn mkdir_as(&self, path: &str, mode: u16, credentials: &Credentials) -> FsResult<()> {
        let parent = match self.parent(path, credentials) {
            // `mkdir /` and `mkdir /a/..`: the target exists.
            Err(Errno::EBUSY | Errno::EINVAL) => return Err(Errno::EEXIST),
            result => result?,
        };
        parent
            .directory
            .create(
                &parent.name,
                InodeKind::Directory,
                Permissions::new(credentials.uid, credentials.gid, mode),
            )
            .map(|_| ())
    }

    pub fn unlink(&self, path: &str) -> FsResult<()> {
        self.unlink_as(path, &Credentials::ROOT)
    }

    pub fn unlink_as(&self, path: &str, credentials: &Credentials) -> FsResult<()> {
        let parent = match self.parent(path, credentials) {
            Err(Errno::EBUSY) => return Err(Errno::EISDIR),
            result => result?,
        };
        if self.is_mount_point(&parent.path) {
            return Err(Errno::EBUSY);
        }
        parent.directory.unlink(&parent.name)
    }

    pub fn rmdir(&self, path: &str) -> FsResult<()> {
        self.rmdir_as(path, &Credentials::ROOT)
    }

    pub fn rmdir_as(&self, path: &str, credentials: &Credentials) -> FsResult<()> {
        let parent = self.parent(path, credentials)?;
        if self.is_mount_point(&parent.path) {
            return Err(Errno::EBUSY);
        }
        parent.directory.rmdir(&parent.name)
    }

    pub fn rename(&self, old: &str, new: &str) -> FsResult<()> {
        self.rename_as(old, new, &Credentials::ROOT)
    }

    pub fn rename_as(&self, old: &str, new: &str, credentials: &Credentials) -> FsResult<()> {
        let source = self.parent(old, credentials)?;
        let target = self.parent(new, credentials)?;
        if self.is_mount_point(&source.path) || self.is_mount_point(&target.path) {
            return Err(Errno::EBUSY);
        }
        if source.directory.stat().fs_id != target.directory.stat().fs_id {
            return Err(Errno::EXDEV);
        }
        source
            .directory
            .rename(&source.name, &target.directory, &target.name)
    }

    /// The inode at `path` (for in-kernel users that hold no descriptor).
    pub fn lookup(&self, path: &str) -> FsResult<Arc<dyn Inode>> {
        self.walk(path, &Credentials::ROOT).map(|(inode, _)| inode)
    }

    #[cfg(not(host_model))]
    pub(crate) fn bind_socket(
        &self,
        path: &str,
        socket: &Arc<super::local::Socket>,
        credentials: &Credentials,
    ) -> FsResult<()> {
        let parent = self.parent(path, credentials)?;
        let directory = parent
            .directory
            .as_any()
            .downcast_ref::<super::ramfs::RamDir>()
            .ok_or(Errno::EROFS)?;
        directory.bind_socket(
            &parent.name,
            socket,
            Permissions::new(credentials.uid, credentials.gid, 0o600),
        )
    }

    #[cfg(not(host_model))]
    pub(crate) fn socket_address(
        &self,
        path: &str,
        credentials: &Credentials,
    ) -> FsResult<alloc::sync::Weak<super::local::Socket>> {
        let (inode, _) = self.walk(path, credentials)?;
        inode.permissions().check(credentials, WRITE)?;
        inode
            .as_any()
            .downcast_ref::<super::local::Address>()
            .map(|address| address.socket.clone())
            .ok_or(Errno::ECONNREFUSED)
    }

    pub fn executable(&self, path: &str, credentials: &Credentials) -> FsResult<Arc<dyn Inode>> {
        let (inode, _) = self.walk(path, credentials)?;
        let permissions = inode.permissions();
        if inode.kind() != InodeKind::File
            || (credentials.uid == 0 && permissions.mode & 0o111 == 0)
        {
            return Err(Errno::EACCES);
        }
        permissions.check(credentials, EXECUTE)?;
        Ok(inode)
    }
}
