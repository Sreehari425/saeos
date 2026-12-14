//! Files and directories by path.

use crate::errno::{Errno, Result, check};
use crate::io::{File, c_path};
use crate::raw;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileType {
    File,
    Directory,
    CharDevice,
    Other,
}

impl FileType {
    fn from_mode(mode: u32) -> Self {
        match mode & 0o170000 {
            0o100000 => Self::File,
            0o040000 => Self::Directory,
            0o020000 => Self::CharDevice,
            _ => Self::Other,
        }
    }

    fn from_dirent(kind: u8) -> Self {
        match kind {
            8 => Self::File,
            4 => Self::Directory,
            2 => Self::CharDevice,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metadata {
    pub file_type: FileType,
    pub size: u64,
    pub inode: u64,
    pub nlink: u64,
    /// Nanoseconds since the Unix epoch, when the filesystem supplies a time.
    pub mtime_ns: Option<u64>,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
}

pub fn metadata(path: &str) -> Result<Metadata> {
    let mut stat = [0u8; 144];
    check(raw::stat(&c_path(path)?, &mut stat))?;
    Ok(decode_metadata(&stat))
}

/// Get metadata from the opened descriptor.
pub fn metadata_fd(fd: u32) -> Result<Metadata> {
    let mut stat = [0u8; 144];
    check(unsafe { raw::syscall3(raw::nr::FSTAT, fd.into(), stat.as_mut_ptr() as u64, 0) })?;
    Ok(decode_metadata(&stat))
}

fn decode_metadata(stat: &[u8; 144]) -> Metadata {
    let field64 = |offset: usize| u64::from_le_bytes(stat[offset..offset + 8].try_into().unwrap());
    let field32 = |offset: usize| u32::from_le_bytes(stat[offset..offset + 4].try_into().unwrap());
    let mode = field32(24);
    let mtime_ns = field64(88) * crate::time::NANOS_PER_SECOND + field64(96);
    Metadata {
        file_type: FileType::from_mode(mode),
        size: field64(48),
        inode: field64(8),
        nlink: field64(16),
        mtime_ns: (mtime_ns != 0).then_some(mtime_ns),
        mode: mode & 0o7777,
        uid: field32(28),
        gid: field32(32),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub file_type: FileType,
}

/// Every entry of a directory (without `.` and `..`), in the order the
/// filesystem lists them.
pub fn read_dir(path: &str) -> Result<Vec<DirEntry>> {
    const O_DIRECTORY: u64 = 0o200000;
    let fd = check(raw::open(&c_path(path)?, raw::O_RDONLY | O_DIRECTORY))? as u32;
    let mut entries = Vec::new();
    let mut buffer = [0u8; 4096];
    let result = loop {
        let count = match check(raw::getdents64(fd, &mut buffer)) {
            Ok(0) => break Ok(entries),
            Ok(count) => count as usize,
            Err(error) => break Err(error),
        };
        // struct linux_dirent64: ino, off, reclen (u16), type (u8), name.
        let mut offset = 0;
        while offset + 19 <= count {
            let record = &buffer[offset..count];
            let length = usize::from(u16::from_le_bytes([record[16], record[17]]));
            if length < 19 || length > record.len() {
                break;
            }
            let name = &record[19..length];
            let name = &name[..name
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(name.len())];
            entries.push(DirEntry {
                name: String::from_utf8_lossy(name).into_owned(),
                file_type: FileType::from_dirent(record[18]),
            });
            offset += length;
        }
    };
    raw::close(fd);
    result
}

pub fn read(path: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn read_to_string(path: &str) -> Result<String> {
    String::from_utf8(read(path)?).map_err(|_| Errno::EINVAL)
}

pub fn write(path: &str, bytes: &[u8]) -> Result<()> {
    File::create(path)?.write_all(bytes)
}

pub fn create_dir(path: &str) -> Result<()> {
    check(raw::mkdir(&c_path(path)?, 0o755)).map(|_| ())
}

pub fn remove_file(path: &str) -> Result<()> {
    check(raw::unlink(&c_path(path)?)).map(|_| ())
}

pub fn remove_dir(path: &str) -> Result<()> {
    check(raw::rmdir(&c_path(path)?)).map(|_| ())
}

pub fn chmod(path: &str, mode: u32) -> Result<()> {
    let path = c_path(path)?;
    check(unsafe { raw::syscall3(raw::nr::CHMOD, path.as_ptr() as u64, mode.into(), 0) })
        .map(|_| ())
}

pub fn chown(path: &str, uid: Option<u32>, gid: Option<u32>) -> Result<()> {
    let path = c_path(path)?;
    check(unsafe {
        raw::syscall3(
            raw::nr::CHOWN,
            path.as_ptr() as u64,
            uid.unwrap_or(u32::MAX).into(),
            gid.unwrap_or(u32::MAX).into(),
        )
    })
    .map(|_| ())
}

pub fn rename(old: &str, new: &str) -> Result<()> {
    check(raw::rename(&c_path(old)?, &c_path(new)?)).map(|_| ())
}

pub fn symlink(target: &str, linkpath: &str) -> Result<()> {
    let target = c_path(target)?;
    let linkpath = c_path(linkpath)?;
    check(unsafe {
        raw::syscall3(
            raw::nr::SYMLINK,
            target.as_ptr() as u64,
            linkpath.as_ptr() as u64,
            0,
        )
    })
    .map(|_| ())
}

pub fn link(oldpath: &str, newpath: &str) -> Result<()> {
    let oldpath = c_path(oldpath)?;
    let newpath = c_path(newpath)?;
    check(unsafe {
        raw::syscall3(
            raw::nr::LINK,
            oldpath.as_ptr() as u64,
            newpath.as_ptr() as u64,
            0,
        )
    })
    .map(|_| ())
}

pub fn readlink(path: &str) -> Result<String> {
    let path = c_path(path)?;
    let mut buf = alloc::vec![0u8; 4096];
    let n = check(unsafe {
        raw::syscall3(
            raw::nr::READLINK,
            path.as_ptr() as u64,
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
        )
    })? as usize;
    buf.truncate(n);
    String::from_utf8(buf).map_err(|_| Errno::EINVAL)
}

pub fn fsync(fd: i32) -> Result<()> {
    check(unsafe { raw::syscall3(raw::nr::FSYNC, fd as u64, 0, 0) }).map(|_| ())
}

pub fn sync() -> Result<()> {
    check(unsafe { raw::syscall3(raw::nr::SYNC, 0, 0, 0) }).map(|_| ())
}

pub fn mount(source: &str, target: &str, fstype: &str, read_only: bool) -> Result<()> {
    let source = c_path(source)?;
    let target = c_path(target)?;
    let fstype = c_path(fstype)?;
    let flags = u64::from(read_only);
    check(unsafe {
        raw::syscall6(
            raw::nr::MOUNT,
            [
                source.as_ptr() as u64,
                target.as_ptr() as u64,
                fstype.as_ptr() as u64,
                flags,
                0,
                0,
            ],
        )
    })
    .map(|_| ())
}

pub fn umount(target: &str) -> Result<()> {
    let target = c_path(target)?;
    check(unsafe { raw::syscall3(raw::nr::UMOUNT2, target.as_ptr() as u64, 0, 0) }).map(|_| ())
}
