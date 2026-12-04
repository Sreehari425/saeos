//! Sysfs, the read-only tree of kernel attributes mounted at `/sys`.

use super::credentials::{Credentials, Permissions};
use super::errno::{Errno, FsResult};
use super::file::OpenFlags;
use super::inode::{DirEntry, FileSystem, Inode, InodeKind, Stat, new_fs_id};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;

pub enum Entry {
    Directory(Vec<(String, Entry)>),
    File(Box<dyn Fn() -> FsResult<Vec<u8>> + Send + Sync>),
}

struct Directory {
    stat: Stat,
    entries: Vec<(String, Arc<dyn Inode>)>,
}

impl Inode for Directory {
    fn stat(&self) -> Stat {
        self.stat
    }

    fn lookup(&self, name: &str) -> FsResult<Arc<dyn Inode>> {
        self.entries
            .iter()
            .find(|(entry, _)| entry == name)
            .map(|(_, inode)| inode.clone())
            .ok_or(Errno::ENOENT)
    }

    fn entries(&self) -> FsResult<Vec<DirEntry>> {
        Ok(self
            .entries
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

    fn create(&self, _: &str, _: InodeKind, _: Permissions) -> FsResult<Arc<dyn Inode>> {
        Err(Errno::EROFS)
    }

    fn unlink(&self, _: &str) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    fn rmdir(&self, _: &str) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    fn rename(&self, _: &str, _: &Arc<dyn Inode>, _: &str) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Attribute {
    stat: Stat,
    generate: Box<dyn Fn() -> FsResult<Vec<u8>> + Send + Sync>,
}

impl Inode for Attribute {
    fn stat(&self) -> Stat {
        self.stat
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let contents = (self.generate)()?;
        let Some(rest) = usize::try_from(offset)
            .ok()
            .and_then(|start| contents.get(start..))
        else {
            return Ok(0);
        };
        let count = rest.len().min(buf.len());
        buf[..count].copy_from_slice(&rest[..count]);
        Ok(count)
    }

    fn write_at(&self, _: u64, _: &[u8]) -> FsResult<usize> {
        Err(Errno::EROFS)
    }

    fn truncate(&self, _: u64) -> FsResult<()> {
        Err(Errno::EROFS)
    }

    fn open(&self, flags: OpenFlags, _: &Credentials) -> FsResult<Option<Arc<dyn Inode>>> {
        if flags.contains(OpenFlags::WRITE) || flags.contains(OpenFlags::TRUNC) {
            return Err(Errno::EROFS);
        }
        Ok(None)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Entry {
    pub fn file(generate: impl Fn() -> FsResult<Vec<u8>> + Send + Sync + 'static) -> Self {
        Self::File(Box::new(generate))
    }

    fn into_inode(self, fs_id: u64, next_ino: &mut u64) -> Arc<dyn Inode> {
        let ino = *next_ino;
        *next_ino += 1;
        let stat = |kind, nlink, mode| Stat {
            ino,
            fs_id,
            kind,
            size: 0,
            nlink,
            mtime_ns: 0,
            permissions: Permissions::root(mode),
        };

        match self {
            Self::Directory(entries) => {
                let nlink = 2 + entries
                    .iter()
                    .filter(|(_, entry)| matches!(entry, Self::Directory(_)))
                    .count() as u32;
                Arc::new(Directory {
                    stat: stat(InodeKind::Directory, nlink, 0o555),
                    entries: entries
                        .into_iter()
                        .map(|(name, entry)| (name, entry.into_inode(fs_id, next_ino)))
                        .collect(),
                })
            }
            Self::File(generate) => Arc::new(Attribute {
                stat: stat(InodeKind::File, 1, 0o444),
                generate,
            }),
        }
    }
}

pub struct SysFs {
    root: Arc<dyn Inode>,
}

impl SysFs {
    /// Builds the fixed tree in the supplied directory order.
    pub fn new(entries: Vec<(String, Entry)>) -> Arc<Self> {
        let mut next_ino = 1;
        Arc::new(Self {
            root: Entry::Directory(entries).into_inode(new_fs_id(), &mut next_ino),
        })
    }
}

impl FileSystem for SysFs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn name(&self) -> &'static str {
        "sysfs"
    }

    fn is_read_only(&self) -> bool {
        true
    }
}
