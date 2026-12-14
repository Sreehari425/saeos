//! Account and group records from the local image.

use crate::{Errno, Result, fs};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub shell: String,
}

pub struct Group {
    pub name: String,
    pub gid: u32,
    pub members: Vec<String>,
}

pub struct Accounts {
    users: Vec<Account>,
    groups: Vec<Group>,
}

fn records(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

fn name(value: &str) -> Result<String> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return Err(Errno::EINVAL);
    }
    Ok(value.to_string())
}

fn id(value: &str) -> Result<u32> {
    value
        .parse()
        .ok()
        .filter(|&id| id != u32::MAX)
        .ok_or(Errno::EINVAL)
}

fn absolute_path(value: &str) -> Result<String> {
    if !value.starts_with('/') || value.as_bytes().contains(&0) {
        return Err(Errno::EINVAL);
    }
    Ok(value.to_string())
}

impl Accounts {
    pub fn load() -> Result<Self> {
        Self::parse(
            &fs::read_to_string("/etc/passwd")?,
            &fs::read_to_string("/etc/group")?,
        )
    }

    pub fn parse(passwd: &str, group: &str) -> Result<Self> {
        let mut users: Vec<Account> = Vec::new();
        for line in records(passwd) {
            let fields: Vec<_> = line.split(':').collect();
            let [user, _, uid, gid, _, home, shell] = fields.as_slice() else {
                return Err(Errno::EINVAL);
            };
            let account = Account {
                name: name(user)?,
                uid: id(uid)?,
                gid: id(gid)?,
                home: absolute_path(home)?,
                shell: absolute_path(shell)?,
            };
            if users
                .iter()
                .any(|user| user.name == account.name || user.uid == account.uid)
            {
                return Err(Errno::EINVAL);
            }
            users.push(account);
        }

        let mut groups: Vec<Group> = Vec::new();
        for line in records(group) {
            let fields: Vec<_> = line.split(':').collect();
            let [group, _, gid, members] = fields.as_slice() else {
                return Err(Errno::EINVAL);
            };
            let group = Group {
                name: name(group)?,
                gid: id(gid)?,
                members: if members.is_empty() {
                    Vec::new()
                } else {
                    members.split(',').map(name).collect::<Result<_>>()?
                },
            };
            if groups
                .iter()
                .any(|existing| existing.name == group.name || existing.gid == group.gid)
            {
                return Err(Errno::EINVAL);
            }
            groups.push(group);
        }
        Ok(Self { users, groups })
    }

    pub fn user(&self, name: &str) -> Option<&Account> {
        self.users.iter().find(|account| account.name == name)
    }

    pub fn user_by_id(&self, uid: u32) -> Option<&Account> {
        self.users.iter().find(|account| account.uid == uid)
    }

    pub fn group(&self, name: &str) -> Option<&Group> {
        self.groups.iter().find(|group| group.name == name)
    }

    pub fn group_by_id(&self, gid: u32) -> Option<&Group> {
        self.groups.iter().find(|group| group.gid == gid)
    }

    pub fn group_at(&self, index: usize) -> Option<&Group> {
        self.groups.get(index)
    }

    pub fn supplementary_groups(&self, account: &Account) -> Vec<u32> {
        self.groups
            .iter()
            .filter(|group| group.gid != account.gid && group.members.contains(&account.name))
            .map(|group| group.gid)
            .collect()
    }
}
