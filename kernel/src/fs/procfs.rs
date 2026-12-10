//! Registered proc entries. Existing files remain generated on each read;
//! controls and discovery files capture a consistent snapshot per open.
use super::credentials::{Credentials, Permissions};
use super::errno::{Errno, FsResult};
use super::file::OpenFlags;
use super::inode::{DirEntry, FileSystem, Inode, InodeKind, Stat, new_fs_id};
use alloc::{string::ToString, sync::Arc, vec::Vec};
use core::any::Any;

pub type Generator = Arc<dyn Fn() -> Vec<u8> + Send + Sync>;
pub type Setter = Arc<dyn Fn(&[u8]) -> FsResult<()> + Send + Sync>;

pub enum Entry {
    File(Generator),
    Snapshot(Generator),
    Setting { read: Generator, write: Setter },
    Directory(Vec<(&'static str, Entry)>),
}

struct ProcFile {
    stat: Stat,
    generate: Generator,
    setter: Option<Setter>,
    snapshot_on_open: bool,
    snapshot: Option<Vec<u8>>,
}
impl Inode for ProcFile {
    fn stat(&self) -> Stat {
        self.stat
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let generated;
        let contents = if let Some(snapshot) = &self.snapshot {
            snapshot
        } else {
            generated = (self.generate)();
            &generated
        };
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
    fn write_at_as(&self, offset: u64, buf: &[u8], credentials: &Credentials) -> FsResult<usize> {
        let setter = self.setter.as_ref().ok_or(Errno::EROFS)?;
        if credentials.uid != 0 {
            return Err(Errno::EPERM);
        }
        if offset != 0 {
            return Err(Errno::EINVAL);
        }
        if buf.len() > 4096 {
            return Err(Errno::E2BIG);
        }
        if !buf.is_empty() {
            setter(buf)?;
        }
        Ok(buf.len())
    }
    fn truncate(&self, size: u64) -> FsResult<()> {
        if self.setter.is_some() && size == 0 {
            Ok(())
        } else {
            Err(Errno::EROFS)
        }
    }
    fn open(&self, flags: OpenFlags, _: &Credentials) -> FsResult<Option<Arc<dyn Inode>>> {
        if self.setter.is_some() && flags.contains(OpenFlags::APPEND) {
            return Err(Errno::EINVAL);
        }
        if !self.snapshot_on_open {
            return Ok(None);
        }
        Ok(Some(Arc::new(Self {
            stat: self.stat,
            generate: self.generate.clone(),
            setter: self.setter.clone(),
            snapshot_on_open: false,
            snapshot: Some((self.generate)()),
        })))
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
struct ProcDirectory {
    stat: Stat,
    files: Vec<(&'static str, Arc<dyn Inode>)>,
}
impl Inode for ProcDirectory {
    fn stat(&self) -> Stat {
        self.stat
    }
    fn lookup(&self, name: &str) -> FsResult<Arc<dyn Inode>> {
        self.files
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, f)| f.clone())
            .ok_or(Errno::ENOENT)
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
    fn entries(&self) -> FsResult<Vec<DirEntry>> {
        Ok(self
            .files
            .iter()
            .map(|(name, file)| DirEntry {
                name: name.to_string(),
                ino: file.stat().ino,
                kind: file.kind(),
            })
            .collect())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
pub struct ProcFs {
    root: Arc<dyn Inode>,
}
impl ProcFs {
    pub fn new(files: Vec<(&'static str, Generator)>) -> Arc<Self> {
        Self::with_entries(
            files
                .into_iter()
                .map(|(name, read)| (name, Entry::File(read)))
                .collect(),
        )
    }
    pub fn with_entries(entries: Vec<(&'static str, Entry)>) -> Arc<Self> {
        fn node(entry: Entry, fs_id: u64, next: &mut u64) -> Arc<dyn Inode> {
            let ino = *next;
            *next += 1;
            let directory = matches!(&entry, Entry::Directory(_));
            let writable = matches!(&entry, Entry::Setting { .. });
            let stat = Stat {
                ino,
                fs_id,
                kind: if directory {
                    InodeKind::Directory
                } else {
                    InodeKind::File
                },
                size: 0,
                nlink: if directory { 2 } else { 1 },
                mtime_ns: 0,
                permissions: Permissions::root(if directory {
                    0o755
                } else if writable {
                    0o644
                } else {
                    0o444
                }),
            };
            if let Entry::Directory(children) = entry {
                return Arc::new(ProcDirectory {
                    stat,
                    files: children
                        .into_iter()
                        .map(|(n, e)| (n, node(e, fs_id, next)))
                        .collect(),
                });
            }
            let (generate, setter, snapshot_on_open) = match entry {
                Entry::File(read) => (read, None, false),
                Entry::Snapshot(read) => (read, None, true),
                Entry::Setting { read, write } => (read, Some(write), true),
                _ => unreachable!(),
            };
            Arc::new(ProcFile {
                stat,
                generate,
                setter,
                snapshot_on_open,
                snapshot: None,
            })
        }
        Arc::new(Self {
            root: node(Entry::Directory(entries), new_fs_id(), &mut 1),
        })
    }
}
impl FileSystem for ProcFs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }
    fn name(&self) -> &'static str {
        "proc"
    }
}
