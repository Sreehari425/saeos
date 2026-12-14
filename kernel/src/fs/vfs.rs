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
use super::dcache::{Dcache, DcacheHit};
use super::errno::{Errno, FsResult};
use super::file::{Fd, FileTable, OpenFile, OpenFlags, Whence};
use super::inode::{DirEntry, FileSystem, FsStat, Inode, InodeKind, NAME_MAX, Stat};
use super::lock::SleepRwLock;
use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

/// Maximum symbolic links followed in a single path resolution (Linux `MAXSYMLINKS`).
const SYMLINK_MAX: usize = 40;

struct Mount {
    /// Normalized absolute path ("/" or "/dev").
    path: String,
    root: Arc<dyn Inode>,
    filesystem: Arc<dyn FileSystem>,
}

pub struct Vfs {
    mounts: SleepRwLock<Vec<Mount>>,
    dcache: Dcache,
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
            mounts: SleepRwLock::new(Vec::new()),
            dcache: Dcache::new(),
        }
    }

    /// Mount `filesystem` at `path`. The first mount must be `/`; later
    /// mount points must be existing directories.
    pub fn mount(&self, path: &str, filesystem: Arc<dyn FileSystem>) -> FsResult<()> {
        let normalized = if self.mounts.read().is_empty() {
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
        let mut mounts = self.mounts.write();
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

    /// Unmount the filesystem mounted at `path`, flushing dirty data first.
    pub fn unmount(&self, path: &str) -> FsResult<()> {
        let (_, normalized) = self.walk(path, &Credentials::ROOT)?;
        if normalized == "/" {
            return Err(Errno::EBUSY);
        }
        let filesystem = {
            let mounts = self.mounts.read();
            let prefix = {
                let mut s = normalized.clone();
                s.push('/');
                s
            };
            if mounts.iter().any(|m| m.path.starts_with(&prefix)) {
                return Err(Errno::EBUSY);
            }
            mounts
                .iter()
                .find(|m| m.path == normalized)
                .map(|m| m.filesystem.clone())
                .ok_or(Errno::EINVAL)?
        };
        filesystem.unmount()?;
        self.dcache.invalidate_fs(filesystem.root().stat().fs_id);
        let mut mounts = self.mounts.write();
        let Some(index) = mounts.iter().position(|m| m.path == normalized) else {
            return Err(Errno::EINVAL);
        };
        mounts.remove(index);
        Ok(())
    }

    /// Flush all mounted filesystems to stable storage.
    pub fn sync_all(&self) -> FsResult<()> {
        let filesystems: Vec<Arc<dyn FileSystem>> = self
            .mounts
            .read()
            .iter()
            .map(|m| m.filesystem.clone())
            .collect();
        let mut first_err = None;
        for fs in filesystems {
            if let Err(err) = fs.sync()
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// `(mount path, filesystem name, read-only)` for every mount.
    pub fn mounts(&self) -> Vec<(String, &'static str, bool)> {
        self.mounts
            .read()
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
            .read()
            .iter()
            .find(|mount| mount.path == path)
            .map(|mount| mount.root.clone())
    }

    fn is_mount_point(&self, path: &str) -> bool {
        self.mounts.read().iter().any(|mount| mount.path == path)
    }

    fn lookup_child(&self, dir: &Arc<dyn Inode>, name: &str) -> FsResult<Arc<dyn Inode>> {
        if !dir.cacheable_lookups() {
            return dir.lookup(name);
        }
        let st = dir.stat();
        if let Some(hit) = self.dcache.lookup(st.fs_id, st.ino, name) {
            return match hit {
                DcacheHit::Positive(child) => Ok(child),
                DcacheHit::Negative => Err(Errno::ENOENT),
            };
        }
        match dir.lookup(name) {
            Ok(child) => {
                self.dcache.insert_positive(st.fs_id, st.ino, name, &child);
                Ok(child)
            }
            Err(Errno::ENOENT) => {
                self.dcache.insert_negative(st.fs_id, st.ino, name);
                Err(Errno::ENOENT)
            }
            Err(err) => Err(err),
        }
    }

    fn invalidate_dentry(&self, dir: &Arc<dyn Inode>, name: &str) {
        if dir.cacheable_lookups() {
            let st = dir.stat();
            self.dcache.invalidate(st.fs_id, st.ino, name);
        }
    }

    /// Resolve a user-supplied `path`, following a trailing symbolic link.
    fn walk(&self, path: &str, credentials: &Credentials) -> FsResult<(Arc<dyn Inode>, String)> {
        if path.is_empty() {
            return Err(Errno::ENOENT);
        }
        self.walk_from_root(path, credentials, true)
    }

    /// Resolve a user-supplied `path` without following a trailing symbolic link
    /// (unless `path` ends with `/`).
    fn walk_nofollow(
        &self,
        path: &str,
        credentials: &Credentials,
    ) -> FsResult<(Arc<dyn Inode>, String)> {
        if path.is_empty() {
            return Err(Errno::ENOENT);
        }
        self.walk_from_root(path, credentials, false)
    }

    /// Resolve `path` to an inode and its normalized path; "" is `/`.
    fn walk_from_root(
        &self,
        path: &str,
        credentials: &Credentials,
        follow_final: bool,
    ) -> FsResult<(Arc<dyn Inode>, String)> {
        let root = self.mounted_root("/").ok_or(Errno::ENOENT)?;
        let mut stack: Vec<(String, Arc<dyn Inode>)> =
            alloc::vec![(String::from("/"), root.clone())];
        let mut pending: VecDeque<String> = path
            .split('/')
            .filter(|c| !c.is_empty())
            .map(String::from)
            .collect();
        let mut trailing_slash = path.ends_with('/');
        let mut symlinks_followed = 0usize;

        while let Some(component) = pending.pop_front() {
            let (current_path, current) = stack.last().expect("walk stack is never empty");
            if current.kind() != InodeKind::Directory {
                return Err(Errno::ENOTDIR);
            }
            current.permissions().check(credentials, EXECUTE)?;
            match component.as_str() {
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
                            self.lookup_child(current, name)?;
                            mounted
                        }
                        None => self.lookup_child(current, name)?,
                    };
                    let is_last = pending.is_empty();
                    if child.kind() == InodeKind::Symlink
                        && (!is_last || follow_final || trailing_slash)
                    {
                        symlinks_followed += 1;
                        if symlinks_followed > SYMLINK_MAX {
                            return Err(Errno::ELOOP);
                        }
                        let target = child.readlink()?;
                        if target.is_empty() {
                            return Err(Errno::ENOENT);
                        }
                        if target.starts_with('/') {
                            stack.truncate(1);
                            stack[0] = (String::from("/"), root.clone());
                        }
                        if is_last && target.ends_with('/') {
                            trailing_slash = true;
                        }
                        let parts: Vec<String> = target
                            .split('/')
                            .filter(|c| !c.is_empty())
                            .map(String::from)
                            .collect();
                        for part in parts.into_iter().rev() {
                            pending.push_front(part);
                        }
                    } else {
                        stack.push((child_path, child));
                    }
                }
            }
        }
        let (normalized, inode) = stack.pop().expect("walk stack is never empty");
        if trailing_slash {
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
        let (directory, directory_normalized) =
            self.walk_from_root(directory_path, credentials, true)?;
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

    pub fn lstat(&self, path: &str) -> FsResult<Stat> {
        self.lstat_as(path, &Credentials::ROOT)
    }

    pub fn lstat_as(&self, path: &str, credentials: &Credentials) -> FsResult<Stat> {
        self.walk_nofollow(path, credentials)
            .map(|(inode, _)| inode.stat())
    }

    pub fn symlink(&self, target: &str, linkpath: &str) -> FsResult<()> {
        self.symlink_as(target, linkpath, &Credentials::ROOT)
    }

    pub fn symlink_as(
        &self,
        target: &str,
        linkpath: &str,
        credentials: &Credentials,
    ) -> FsResult<()> {
        if target.is_empty() || linkpath.ends_with('/') {
            return Err(Errno::ENOENT);
        }
        let parent = match self.parent(linkpath, credentials) {
            Err(Errno::EBUSY | Errno::EINVAL) => return Err(Errno::EEXIST),
            result => result?,
        };
        let created = parent.directory.symlink(
            &parent.name,
            target,
            Permissions::new(credentials.uid, credentials.gid, 0o777),
        )?;
        self.invalidate_dentry(&parent.directory, &parent.name);
        let _ = created;
        Ok(())
    }

    pub fn readlink(&self, path: &str) -> FsResult<String> {
        self.readlink_as(path, &Credentials::ROOT)
    }

    pub fn readlink_as(&self, path: &str, credentials: &Credentials) -> FsResult<String> {
        let (inode, _) = self.walk_nofollow(path, credentials)?;
        inode.readlink()
    }

    pub fn link(&self, oldpath: &str, newpath: &str) -> FsResult<()> {
        self.link_as(oldpath, newpath, &Credentials::ROOT)
    }

    pub fn link_as(&self, oldpath: &str, newpath: &str, credentials: &Credentials) -> FsResult<()> {
        let (target, _) = self.walk_nofollow(oldpath, credentials)?;
        if target.kind() == InodeKind::Directory {
            return Err(Errno::EPERM);
        }
        let parent = match self.parent(newpath, credentials) {
            Err(Errno::EBUSY | Errno::EINVAL) => return Err(Errno::EEXIST),
            result => result?,
        };
        if parent.directory.stat().fs_id != target.stat().fs_id {
            return Err(Errno::EXDEV);
        }
        parent.directory.link(&parent.name, &target)?;
        self.invalidate_dentry(&parent.directory, &parent.name);
        Ok(())
    }

    pub fn fsync(&self, files: &FileTable, fd: Fd, data_only: bool) -> FsResult<()> {
        let file = files.get(fd)?;
        file.inode.sync(data_only)
    }

    pub fn statfs(&self, path: &str, credentials: &Credentials) -> FsResult<FsStat> {
        let (inode, _) = self.walk(path, credentials)?;
        let fs_id = inode.stat().fs_id;
        let mounts = self.mounts.read();
        mounts
            .iter()
            .find(|m| m.root.stat().fs_id == fs_id)
            .map(|m| m.filesystem.statfs())
            .ok_or(Errno::ENOENT)
    }

    pub fn fstatfs(&self, files: &FileTable, fd: Fd) -> FsResult<FsStat> {
        let file = files.get(fd)?;
        let fs_id = file.inode.stat().fs_id;
        let mounts = self.mounts.read();
        mounts
            .iter()
            .find(|m| m.root.stat().fs_id == fs_id)
            .map(|m| m.filesystem.statfs())
            .ok_or(Errno::EBADF)
    }

    pub fn set_times_as(
        &self,
        path: &str,
        atime_ns: Option<u64>,
        mtime_ns: Option<u64>,
        follow_symlinks: bool,
        credentials: &Credentials,
    ) -> FsResult<()> {
        let (inode, _) = if follow_symlinks {
            self.walk(path, credentials)?
        } else {
            self.walk_nofollow(path, credentials)?
        };
        let perms = inode.permissions();
        if credentials.uid != 0 && credentials.uid != perms.uid {
            perms.check(credentials, WRITE)?;
        }
        inode.set_times(atime_ns, mtime_ns)
    }

    pub fn fset_times(
        &self,
        files: &FileTable,
        fd: Fd,
        atime_ns: Option<u64>,
        mtime_ns: Option<u64>,
        credentials: &Credentials,
    ) -> FsResult<()> {
        let file = files.get(fd)?;
        let perms = file.inode.permissions();
        if credentials.uid != 0 && credentials.uid != perms.uid {
            perms.check(credentials, WRITE)?;
        }
        file.inode.set_times(atime_ns, mtime_ns)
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
            permissions.mode = mode & super::credentials::MODE_MASK;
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
        let (inode, _) = self.walk(path, credentials)?;
        Self::chown_inode(&*inode, uid, gid, credentials)
    }

    pub fn lchown(
        &self,
        path: &str,
        uid: Option<u32>,
        gid: Option<u32>,
        credentials: &Credentials,
    ) -> FsResult<()> {
        let (inode, _) = self.walk_nofollow(path, credentials)?;
        Self::chown_inode(&*inode, uid, gid, credentials)
    }

    pub fn fchown(
        &self,
        files: &FileTable,
        fd: Fd,
        uid: Option<u32>,
        gid: Option<u32>,
        credentials: &Credentials,
    ) -> FsResult<()> {
        let file = files.get(fd)?;
        Self::chown_inode(&*file.inode, uid, gid, credentials)
    }

    fn chown_inode(
        inode: &dyn Inode,
        uid: Option<u32>,
        gid: Option<u32>,
        credentials: &Credentials,
    ) -> FsResult<()> {
        if credentials.uid != 0 {
            return Err(Errno::EPERM);
        }
        inode.update_permissions(&|permissions| {
            if let Some(uid) = uid {
                permissions.uid = uid;
            }
            if let Some(gid) = gid {
                permissions.gid = gid;
            }
            if uid.is_some() || gid.is_some() {
                permissions.mode &= !super::credentials::S_ISUID;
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
        let follow = !flags.contains(OpenFlags::NOFOLLOW);
        // POSIX: `O_CREAT | O_EXCL` on a dangling symlink must fail with `EEXIST`.
        if flags.contains(OpenFlags::CREATE | OpenFlags::EXCL)
            && self.walk_nofollow(path, credentials).is_ok()
        {
            return Err(Errno::EEXIST);
        }
        let walk_res = if follow {
            self.walk(path, credentials)
        } else {
            self.walk_nofollow(path, credentials)
        };
        let (inode, normalized, created) = match walk_res {
            Ok((inode, normalized)) => {
                if flags.contains(OpenFlags::CREATE | OpenFlags::EXCL) {
                    return Err(Errno::EEXIST);
                }
                if !follow && inode.kind() == InodeKind::Symlink {
                    return Err(Errno::ELOOP);
                }
                (inode, normalized, false)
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
                    Ok(inode) => {
                        self.invalidate_dentry(&parent.directory, &parent.name);
                        (inode, parent.path, true)
                    }
                    // Lost a race with another creator.
                    Err(Errno::EEXIST) if !flags.contains(OpenFlags::EXCL) => {
                        self.invalidate_dentry(&parent.directory, &parent.name);
                        (parent.directory.lookup(&parent.name)?, parent.path, false)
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
            InodeKind::CharDevice | InodeKind::BlockDevice => {}
            InodeKind::Symlink => return Err(Errno::ELOOP),
            InodeKind::Socket | InodeKind::Pipe => return Err(Errno::EOPNOTSUPP),
        }
        let session = inode.open(flags, credentials)?;
        files.insert(OpenFile::from_open(inode, session, flags, Some(normalized)))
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
        if file.inode.kind() == InodeKind::File
            && !buf.is_empty()
            && let Some((ra_start, ra_pages)) = file.advance_readahead(*offset / 4096)
        {
            let fetched = file.inode.advise_readahead(ra_start, ra_pages);
            if fetched > 0 {
                file.note_readahead(ra_start + u64::from(fetched));
            }
        }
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
        if count > 0 && credentials.uid != 0 && file.inode.kind() == InodeKind::File {
            let _ = file.inode.update_permissions(&|permissions| {
                permissions.mode &= !super::credentials::S_ISUID;
                Ok(())
            });
        }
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
            InodeKind::Symlink => Err(Errno::EINVAL),
            InodeKind::File | InodeKind::BlockDevice => file.inode.read_at(offset, buf),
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
            InodeKind::Symlink => Err(Errno::EINVAL),
            InodeKind::File | InodeKind::BlockDevice => {
                let count = file.inode.write_at_as(offset, buf, credentials)?;
                if count > 0 && credentials.uid != 0 && file.inode.kind() == InodeKind::File {
                    let _ = file.inode.update_permissions(&|permissions| {
                        permissions.mode &= !super::credentials::S_ISUID;
                        Ok(())
                    });
                }
                Ok(count)
            }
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
            InodeKind::CharDevice
            | InodeKind::BlockDevice
            | InodeKind::Symlink
            | InodeKind::Socket
            | InodeKind::Pipe => Err(Errno::EINVAL),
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
        parent.directory.create(
            &parent.name,
            InodeKind::Directory,
            Permissions::new(credentials.uid, credentials.gid, mode),
        )?;
        self.invalidate_dentry(&parent.directory, &parent.name);
        Ok(())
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
        parent.directory.unlink(&parent.name)?;
        self.invalidate_dentry(&parent.directory, &parent.name);
        Ok(())
    }

    pub fn rmdir(&self, path: &str) -> FsResult<()> {
        self.rmdir_as(path, &Credentials::ROOT)
    }

    pub fn rmdir_as(&self, path: &str, credentials: &Credentials) -> FsResult<()> {
        let parent = self.parent(path, credentials)?;
        if self.is_mount_point(&parent.path) {
            return Err(Errno::EBUSY);
        }
        parent.directory.rmdir(&parent.name)?;
        self.invalidate_dentry(&parent.directory, &parent.name);
        Ok(())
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
            .rename(&source.name, &target.directory, &target.name)?;
        self.invalidate_dentry(&source.directory, &source.name);
        self.invalidate_dentry(&target.directory, &target.name);
        Ok(())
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
        )?;
        self.invalidate_dentry(&parent.directory, &parent.name);
        Ok(())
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
