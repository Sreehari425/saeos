//! Process identities and the ordinary access bits on filesystem objects.

use super::errno::{Errno, FsResult};
use alloc::vec::Vec;

pub const MAX_GROUPS: usize = 32;
pub const EXECUTE: u16 = 1;
pub const WRITE: u16 = 2;
pub const READ: u16 = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credentials {
    pub uid: u32,
    pub gid: u32,
    pub groups: Vec<u32>,
}

impl Credentials {
    pub const ROOT: Self = Self {
        uid: 0,
        gid: 0,
        groups: Vec::new(),
    };

    pub fn set_uid(&mut self, uid: u32) -> FsResult<()> {
        if self.uid != 0 && self.uid != uid {
            return Err(Errno::EPERM);
        }
        self.uid = uid;
        Ok(())
    }

    pub fn set_gid(&mut self, gid: u32) -> FsResult<()> {
        if self.uid != 0 && self.gid != gid {
            return Err(Errno::EPERM);
        }
        self.gid = gid;
        Ok(())
    }

    pub fn set_groups(&mut self, groups: Vec<u32>) -> FsResult<()> {
        if self.uid != 0 {
            return Err(Errno::EPERM);
        }
        self.groups = groups;
        Ok(())
    }
}

pub enum CredentialChange {
    Uid(u32),
    Gid(u32),
    Groups(Vec<u32>),
}

impl CredentialChange {
    pub fn apply(self, credentials: &mut Credentials) -> FsResult<()> {
        match self {
            Self::Uid(uid) => credentials.set_uid(uid),
            Self::Gid(gid) => credentials.set_gid(gid),
            Self::Groups(groups) => credentials.set_groups(groups),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    pub uid: u32,
    pub gid: u32,
    pub mode: u16,
}

impl Permissions {
    pub const fn new(uid: u32, gid: u32, mode: u16) -> Self {
        Self {
            uid,
            gid,
            mode: mode & 0o777,
        }
    }

    pub const fn root(mode: u16) -> Self {
        Self::new(0, 0, mode)
    }

    pub fn check(self, credentials: &Credentials, requested: u16) -> FsResult<()> {
        if credentials.uid == 0 {
            return Ok(());
        }
        let bits = if credentials.uid == self.uid {
            self.mode >> 6
        } else if credentials.gid == self.gid || credentials.groups.contains(&self.gid) {
            self.mode >> 3
        } else {
            self.mode
        };
        if bits & requested == requested {
            Ok(())
        } else {
            Err(Errno::EACCES)
        }
    }
}
