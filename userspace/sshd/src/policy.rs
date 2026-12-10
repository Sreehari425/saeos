//! Root-owned service configuration, host identity, and login policy.
use crate::crypto::{self, Secret, SigningKey};
use crate::stream::Bytes;
use crate::wire::{self, Reader};
use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::net::{Ipv4Addr, SocketAddrV4};
use libsaeos::accounts::{Account, Accounts};
use libsaeos::fs::{self, FileType};
use libsaeos::io::File;
use libsaeos::{Errno, Result, password};

const ROOT: &str = "/etc/saeos/sshd";
const CONFIG: &str = "/etc/saeos/sshd/config";
const HOST_KEY: &str = "/etc/saeos/sshd/host_ed25519_key";
const SHADOW: &str = "/etc/shadow";
pub const MAX_USER: usize = 64;
pub const MAX_PASSWORD: usize = 256;

#[derive(Clone, Copy)]
pub enum Method {
    PublicKey,
    Password,
}

struct Rule {
    name: String,
    key: bool,
    password: bool,
}

pub struct Approved {
    pub account: Account,
    pub groups: Vec<u32>,
}

pub struct Policy {
    pub bind: SocketAddrV4,
    network: u32,
    mask: u32,
    worker: String,
    pub worker_uid: u32,
    pub worker_gid: u32,
    rules: Vec<Rule>,
}

fn trusted_directory(path: &str) -> Result<()> {
    let metadata = fs::metadata(path)?;
    if metadata.file_type != FileType::Directory || metadata.uid != 0 || metadata.mode & 0o022 != 0
    {
        return Err(Errno::EPERM);
    }
    Ok(())
}

fn protected(path: &str, private: bool, maximum: usize) -> Result<Bytes> {
    for (offset, byte) in path.bytes().enumerate().skip(1) {
        if byte == b'/' {
            trusted_directory(&path[..offset])?;
        }
    }
    let mut file = File::open(path)?;
    let metadata = fs::metadata_fd(file.fd())?;
    if metadata.file_type != FileType::File
        || metadata.uid != 0
        || metadata.gid != 0
        || (if private {
            metadata.mode != 0o600
        } else {
            metadata.mode & 0o022 != 0
        })
    {
        return Err(Errno::EPERM);
    }
    let length = usize::try_from(metadata.size).map_err(|_| Errno::EMSGSIZE)?;
    if length > maximum {
        return Err(Errno::EMSGSIZE);
    }
    let mut value = Bytes(alloc::vec![0; length]);
    let mut offset = 0;
    while offset < length {
        let got = file.read(&mut value.0[offset..])?;
        if got == 0 {
            return Err(Errno::EIO);
        }
        offset += got;
    }
    if file.read(&mut [0])? != 0 {
        return Err(Errno::EMSGSIZE);
    }
    Ok(value)
}

fn utf8(bytes: &[u8]) -> Result<&str> {
    core::str::from_utf8(bytes).map_err(|_| Errno::EINVAL)
}

pub fn user_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_USER
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

impl Policy {
    pub fn load() -> Result<Self> {
        let configuration = protected(CONFIG, false, 8192)?;
        let mut bind = None;
        let mut subnet = None;
        let mut worker = None;
        let mut rules: Vec<Rule> = Vec::new();
        for line in utf8(&configuration.0)?.lines() {
            let mut fields = line.split('#').next().unwrap_or("").split_whitespace();
            let Some(kind) = fields.next() else { continue };
            let value = fields.next().ok_or(Errno::EINVAL)?;
            match kind {
                "listen" if bind.is_none() => {
                    let address: SocketAddrV4 = value.parse().map_err(|_| Errno::EINVAL)?;
                    if address.port() == 0
                        || address.ip().is_unspecified()
                        || address.ip().is_loopback()
                        || address.ip().is_multicast()
                        || address.ip().is_broadcast()
                    {
                        return Err(Errno::EINVAL);
                    }
                    bind = Some(address);
                }
                "allow_from" if subnet.is_none() => {
                    let (address, prefix) = value.split_once('/').ok_or(Errno::EINVAL)?;
                    let address: Ipv4Addr = address.parse().map_err(|_| Errno::EINVAL)?;
                    let prefix: u32 = prefix.parse().map_err(|_| Errno::EINVAL)?;
                    if !(1..=32).contains(&prefix) {
                        return Err(Errno::EINVAL);
                    }
                    let mask = u32::MAX << (32 - prefix);
                    subnet = Some((u32::from(address) & mask, mask));
                }
                "worker" if worker.is_none() && user_name(value) => worker = Some(value),
                "allow"
                    if user_name(value)
                        && rules.len() < 32
                        && !rules.iter().any(|rule| rule.name == value) =>
                {
                    let method = fields.next().ok_or(Errno::EINVAL)?;
                    let (key, password) = match method {
                        "publickey" => (true, false),
                        "password" => (false, true),
                        "publickey,password" => (true, true),
                        _ => return Err(Errno::EINVAL),
                    };
                    rules.push(Rule {
                        name: value.to_string(),
                        key,
                        password,
                    });
                }
                _ => return Err(Errno::EINVAL),
            }
            if fields.next().is_some() {
                return Err(Errno::EINVAL);
            }
        }
        if rules.is_empty() {
            return Err(Errno::EINVAL);
        }
        let worker = worker.ok_or(Errno::EINVAL)?;
        let accounts = accounts()?;
        let record = accounts.user(worker).ok_or(Errno::EINVAL)?;
        if record.uid == 0
            || record.gid == 0
            || accounts.group_by_id(record.gid).is_none()
            || rules.iter().any(|rule| rule.name == worker)
        {
            return Err(Errno::EINVAL);
        }
        if rules.iter().any(|rule| rule.password) {
            let shadow = protected(SHADOW, true, 64 * 1024)?;
            let entries = utf8(&shadow.0)?;
            for rule in rules.iter().filter(|rule| rule.password) {
                if password::shadow_record(entries, &rule.name).is_some_and(|record| {
                    !record.starts_with('!') && password::verify(Some(record), b"1234")
                }) {
                    return Err(Errno::EPERM);
                }
            }
        }
        let (network, mask) = subnet.ok_or(Errno::EINVAL)?;
        Ok(Self {
            bind: bind.ok_or(Errno::EINVAL)?,
            network,
            mask,
            worker: worker.to_string(),
            worker_uid: record.uid,
            worker_gid: record.gid,
            rules,
        })
    }

    pub fn accepts(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & self.mask == self.network
    }

    pub fn methods(&self) -> &[u8] {
        let key = self.rules.iter().any(|rule| rule.key);
        let password = self.rules.iter().any(|rule| rule.password);
        match (key, password) {
            (true, true) => b"publickey,password",
            (true, false) => b"publickey",
            _ => b"password",
        }
    }

    pub fn lookup(&self, user: &[u8], method: Method) -> Option<Approved> {
        let user = utf8(user).ok()?;
        if !user_name(user) {
            return None;
        }
        let rule = self.rules.iter().find(|rule| rule.name == user)?;
        if !match method {
            Method::PublicKey => rule.key,
            Method::Password => rule.password,
        } {
            return None;
        }

        let accounts = accounts().ok()?;
        let approved = accounts.user(user)?;
        if approved.uid == 0
            || approved.uid == self.worker_uid
            || approved.name == self.worker
            || accounts.group_by_id(approved.gid).is_none()
        {
            return None;
        }
        Some(Approved {
            account: Account {
                name: approved.name.clone(),
                uid: approved.uid,
                gid: approved.gid,
                home: approved.home.clone(),
                shell: approved.shell.clone(),
            },
            groups: accounts.supplementary_groups(approved),
        })
    }
}

fn accounts() -> Result<Accounts> {
    let users = protected("/etc/passwd", false, 64 * 1024)?;
    let groups = protected("/etc/group", false, 64 * 1024)?;
    Accounts::parse(utf8(&users.0)?, utf8(&groups.0)?)
}

pub fn password(user: Option<&Approved>, candidate: &[u8]) -> bool {
    let shadow = protected(SHADOW, true, 64 * 1024).ok();
    let records = shadow.as_ref().and_then(|file| utf8(&file.0).ok());
    let record = user.and_then(|user| password::shadow_record(records?, &user.account.name));
    // A protected image starts only with a replacement shadow. The runtime
    // guard also covers changes to the live shadow after starting the broker.
    password::verify(record, candidate) && !crypto::equal(candidate, b"1234")
}

pub fn authorized(user: &Approved, key: &[u8; 32]) -> bool {
    let path = format!("{ROOT}/authorized_keys/{}", user.account.name);
    let Ok(file) = protected(&path, false, 16 * 1024) else {
        return false;
    };
    let Ok(text) = utf8(&file.0) else {
        return false;
    };
    text.lines().any(|line| {
        let mut fields = line.split_whitespace();
        if fields.next() != Some("ssh-ed25519") {
            return false;
        }
        let Some(encoded) = fields.next() else {
            return false;
        };
        let mut decoded = Vec::new();
        wire::base64_into(encoded.as_bytes(), &mut decoded, 128).is_some()
            && wire::public_key(&decoded).is_some_and(|public| crypto::equal(public, key))
    })
}

pub fn host_key() -> Result<SigningKey> {
    let file = protected(HOST_KEY, true, 4096)?;
    let mut lines = utf8(&file.0)?.lines();
    if lines.next() != Some("-----BEGIN OPENSSH PRIVATE KEY-----") {
        return Err(Errno::EINVAL);
    }
    let mut encoded = Bytes(Vec::with_capacity(file.0.len()));
    for line in lines.by_ref() {
        if line == "-----END OPENSSH PRIVATE KEY-----" {
            if lines.next().is_some() {
                return Err(Errno::EINVAL);
            }
            let mut decoded = Bytes(Vec::with_capacity(encoded.0.len()));
            wire::base64_into(&encoded.0, &mut decoded.0, 4096).ok_or(Errno::EINVAL)?;
            return parse_host_key(&decoded.0).ok_or(Errno::EINVAL);
        }
        encoded.0.extend_from_slice(line.as_bytes());
    }
    Err(Errno::EINVAL)
}

fn parse_host_key(decoded: &[u8]) -> Option<SigningKey> {
    let mut root = Reader::new(decoded.strip_prefix(b"openssh-key-v1\0")?);
    if root.string(16)? != b"none"
        || root.string(16)? != b"none"
        || !root.string(0)?.is_empty()
        || root.number()? != 1
    {
        return None;
    }
    let public = wire::public_key(root.string(64)?)?;
    let secret = root.string(4096)?;
    root.end()?;
    if !secret.len().is_multiple_of(8) {
        return None;
    }
    let mut key = Reader::new(secret);
    if key.number()? != key.number()?
        || key.string(24)? != wire::KEY_ALG
        || key.string(32)? != public
    {
        return None;
    }
    let secret = key.string(64)?;
    if secret.len() != 64 || !crypto::equal(&secret[32..], public) {
        return None;
    }
    key.string(1024)?;
    let padding = key.rest();
    if padding.len() > 7 || !padding.iter().copied().eq(1..=padding.len() as u8) {
        return None;
    }
    let seed = Secret::new(secret[..32].try_into().ok()?);
    let signing = SigningKey::new(seed.as_bytes());
    crypto::equal(&signing.public, public).then_some(signing)
}
