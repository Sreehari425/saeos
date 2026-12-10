use crate::fs::lock::Mutex;
use crate::fs::procfs::Entry;
use crate::fs::{Errno, FsResult};
use crate::sysctl::{Registry, Setting, ValueType};
use alloc::{format, sync::Arc, vec::Vec};

pub const MAX_REQUEST: usize = 65536;
pub const MAX_SESSIONS: usize = 256;
pub const MAX_STORAGE: usize = 8 * 1024 * 1024;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Algorithm {
    Sha256,
    HmacSha256,
    Sha512,
    ChaCha20Poly1305,
    Aes128Gcm,
}
pub const ALGORITHMS: [Algorithm; 5] = [
    Algorithm::Sha256,
    Algorithm::HmacSha256,
    Algorithm::Sha512,
    Algorithm::ChaCha20Poly1305,
    Algorithm::Aes128Gcm,
];
impl Algorithm {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::HmacSha256 => "hmac(sha256)",
            Self::Sha512 => "sha512",
            Self::ChaCha20Poly1305 => "rfc7539(chacha20,poly1305)",
            Self::Aes128Gcm => "gcm(aes)",
        }
    }
    pub fn is_aead(self) -> bool {
        matches!(self, Self::ChaCha20Poly1305 | Self::Aes128Gcm)
    }
    pub fn kind(self) -> &'static str {
        if self.is_aead() { "aead" } else { "hash" }
    }
    pub fn key_size(self) -> Option<usize> {
        match self {
            Self::ChaCha20Poly1305 => Some(32),
            Self::Aes128Gcm => Some(16),
            _ => None,
        }
    }
    pub fn lookup(name: &str) -> FsResult<Self> {
        ALGORITHMS
            .into_iter()
            .find(|a| a.name() == name)
            .ok_or(Errno::ENOENT)
    }
}
#[derive(Clone, Copy)]
pub struct Stamp {
    interface: u64,
    algorithm: Option<(Algorithm, u64)>,
}
struct Policy {
    enabled: bool,
    allowed: [bool; 5],
    interface_epoch: u64,
    epochs: [u64; 5],
    sessions: usize,
    request: usize,
}
struct Usage {
    sessions: usize,
    storage: usize,
}
pub struct Service {
    policy: Mutex<Policy>,
    usage: Mutex<Usage>,
    #[cfg(all(test, host_model))]
    fail_allocation: core::sync::atomic::AtomicBool,
}
impl Default for Service {
    fn default() -> Self {
        Self {
            #[cfg(all(test, host_model))]
            fail_allocation: core::sync::atomic::AtomicBool::new(false),
            policy: Mutex::new(Policy {
                enabled: true,
                allowed: [true; 5],
                interface_epoch: 0,
                epochs: [0; 5],
                sessions: 16,
                request: MAX_REQUEST,
            }),
            usage: Mutex::new(Usage {
                sessions: 0,
                storage: 0,
            }),
        }
    }
}
impl Service {
    pub fn create_stamp(&self) -> FsResult<Stamp> {
        let p = self.policy.lock();
        if !p.enabled {
            return Err(Errno::EAFNOSUPPORT);
        }
        Ok(Stamp {
            interface: p.interface_epoch,
            algorithm: None,
        })
    }
    pub fn bind_stamp(&self, stamp: Stamp, a: Algorithm) -> FsResult<Stamp> {
        let p = self.policy.lock();
        Self::check_locked(&p, stamp)?;
        if !p.allowed[a as usize] {
            return Err(Errno::ENOENT);
        }
        Ok(Stamp {
            algorithm: Some((a, p.epochs[a as usize])),
            ..stamp
        })
    }
    fn check_locked(p: &Policy, stamp: Stamp) -> FsResult<()> {
        if !p.enabled || stamp.interface != p.interface_epoch {
            return Err(Errno::EACCES);
        }
        if let Some((a, epoch)) = stamp.algorithm
            && (!p.allowed[a as usize] || epoch != p.epochs[a as usize])
        {
            return Err(Errno::EACCES);
        }
        Ok(())
    }
    /// Linearization point for admission; the lock is released before work.
    pub fn check(&self, stamp: Stamp) -> FsResult<()> {
        Self::check_locked(&self.policy.lock(), stamp)
    }
    pub fn session_limit(&self) -> usize {
        self.policy.lock().sessions
    }
    pub fn request_limit(&self) -> usize {
        self.policy.lock().request
    }
    pub fn update(&self, key: &str, input: &[u8]) -> FsResult<()> {
        if input.len() > 4096 {
            return Err(Errno::E2BIG);
        }
        let text = core::str::from_utf8(input)
            .map_err(|_| Errno::EINVAL)?
            .trim_ascii();
        // Parse outside the publication lock. No partial updates.
        let allowed = if key == "allowed_algorithms" {
            let mut result = [false; 5];
            for name in text.split_ascii_whitespace() {
                let index = Algorithm::lookup(name)? as usize;
                if result[index] {
                    return Err(Errno::EINVAL);
                }
                result[index] = true;
            }
            Some(result)
        } else {
            None
        };
        let number = if matches!(key, "max_sessions_per_process" | "max_request_bytes") {
            if text.is_empty() || !text.bytes().all(|c| c.is_ascii_digit()) {
                return Err(Errno::EINVAL);
            }
            Some(text.parse::<usize>().map_err(|_| Errno::ERANGE)?)
        } else {
            None
        };
        let mut p = self.policy.lock();
        match key {
            "user_api_enabled" => {
                let enabled = match text {
                    "0" => false,
                    "1" => true,
                    _ => return Err(Errno::EINVAL),
                };
                if p.enabled && !enabled {
                    p.interface_epoch = p.interface_epoch.checked_add(1).ok_or(Errno::ERANGE)?;
                }
                p.enabled = enabled;
            }
            "allowed_algorithms" => {
                let allowed = allowed.unwrap();
                let mut epochs = p.epochs;
                for i in 0..ALGORITHMS.len() {
                    if p.allowed[i] && !allowed[i] {
                        epochs[i] = epochs[i].checked_add(1).ok_or(Errno::ERANGE)?;
                    }
                }
                p.allowed = allowed;
                p.epochs = epochs;
            }
            "max_sessions_per_process" => {
                let n = number.unwrap();
                if !(1..=MAX_SESSIONS).contains(&n) {
                    return Err(Errno::ERANGE);
                }
                p.sessions = n;
            }
            "max_request_bytes" => {
                let n = number.unwrap();
                if !(1..=MAX_REQUEST).contains(&n) {
                    return Err(Errno::ERANGE);
                }
                p.request = n;
            }
            _ => return Err(Errno::ENOENT),
        }
        Ok(())
    }
    pub fn read(&self, key: &str) -> Vec<u8> {
        // Copy scalars under the lock; format/allocate afterward.
        let (enabled, allowed, sessions, request) = {
            let p = self.policy.lock();
            (p.enabled, p.allowed, p.sessions, p.request)
        };
        match key {
            "user_api_enabled" => format!("{}\n", usize::from(enabled)).into_bytes(),
            "max_sessions_per_process" => format!("{sessions}\n").into_bytes(),
            "max_request_bytes" => format!("{request}\n").into_bytes(),
            "allowed_algorithms" => {
                let names: Vec<_> = ALGORITHMS
                    .into_iter()
                    .filter(|a| allowed[*a as usize])
                    .map(Algorithm::name)
                    .collect();
                format!("{}\n", names.join(" ")).into_bytes()
            }
            _ => Vec::new(),
        }
    }
    pub fn discovery(&self) -> Vec<u8> {
        let (enabled, allowed) = {
            let p = self.policy.lock();
            (p.enabled, p.allowed)
        };
        let mut output = alloc::string::String::new();
        for a in ALGORITHMS {
            output.push_str(&format!(
                "name: {}\ntype: {}\nuserspace: {}\n",
                a.name(),
                a.kind(),
                if enabled && allowed[a as usize] {
                    "allowed"
                } else {
                    "restricted"
                }
            ));
            if let Some(size) = a.key_size() {
                output.push_str(&format!("keysize: {size}\nivsize: 12\nauthsize: 16\n\n"));
            } else {
                output.push_str(&format!(
                    "digestsize: {}\n\n",
                    if a == Algorithm::Sha512 { 64 } else { 32 }
                ));
            }
        }
        output.into_bytes()
    }
    pub fn register(self: &Arc<Self>, registry: &mut Registry) -> FsResult<()> {
        for (name, key, kind) in [
            (
                "crypto.user_api_enabled",
                "user_api_enabled",
                ValueType::Boolean,
            ),
            (
                "crypto.allowed_algorithms",
                "allowed_algorithms",
                ValueType::Text,
            ),
            (
                "crypto.max_sessions_per_process",
                "max_sessions_per_process",
                ValueType::Unsigned {
                    min: 1,
                    max: MAX_SESSIONS,
                },
            ),
            (
                "crypto.max_request_bytes",
                "max_request_bytes",
                ValueType::Unsigned {
                    min: 1,
                    max: MAX_REQUEST,
                },
            ),
        ] {
            let reader = self.clone();
            let writer = self.clone();
            registry.register(Setting {
                name,
                kind,
                read: Arc::new(move || reader.read(key)),
                write: Arc::new(move |bytes| writer.update(key, bytes)),
            })?;
        }
        Ok(())
    }
    pub fn proc_entries(self: &Arc<Self>) -> Vec<(&'static str, Entry)> {
        let mut registry = Registry::default();
        self.register(&mut registry)
            .expect("unique crypto settings");
        let discovery = self.clone();
        alloc::vec![
            ("sys", registry.into_entry()),
            (
                "crypto",
                Entry::Snapshot(Arc::new(move || discovery.discovery()))
            )
        ]
    }
    pub fn charge(self: &Arc<Self>, bytes: usize, session: bool) -> FsResult<Charge> {
        let mut usage = self.usage.lock();
        let storage = usage
            .storage
            .checked_add(bytes)
            .filter(|n| *n <= MAX_STORAGE)
            .ok_or(Errno::ENOBUFS)?;
        if session && usage.sessions == MAX_SESSIONS {
            return Err(Errno::ENOBUFS);
        }
        usage.storage = storage;
        usage.sessions += usize::from(session);
        Ok(Charge {
            service: self.clone(),
            bytes,
            session,
        })
    }
    /// Testable allocation admission; reservations are already owned by RAII.
    pub fn allocation(&self) -> FsResult<()> {
        #[cfg(all(test, host_model))]
        if self
            .fail_allocation
            .swap(false, core::sync::atomic::Ordering::Relaxed)
        {
            return Err(Errno::ENOMEM);
        }
        Ok(())
    }
    #[cfg(all(test, host_model))]
    pub fn fail_next_allocation(&self) {
        self.fail_allocation
            .store(true, core::sync::atomic::Ordering::Relaxed);
    }
    pub fn usage(&self) -> (usize, usize) {
        let u = self.usage.lock();
        (u.sessions, u.storage)
    }
}
pub struct Charge {
    service: Arc<Service>,
    bytes: usize,
    session: bool,
}
impl Drop for Charge {
    fn drop(&mut self) {
        let mut u = self.service.usage.lock();
        u.sessions -= usize::from(self.session);
        u.storage -= self.bytes;
    }
}
pub fn global() -> Arc<Service> {
    static GLOBAL: Mutex<Option<Arc<Service>>> = Mutex::new(None);
    let mut global = GLOBAL.lock();
    global
        .get_or_insert_with(|| Arc::new(Service::default()))
        .clone()
}

#[cfg(all(test, host_model))]
mod tests {
    use super::*;
    #[test]
    fn epoch_overflow_never_wraps_or_partially_changes_policy() {
        let s = Service::default();
        s.policy.lock().interface_epoch = u64::MAX;
        assert_eq!(s.update("user_api_enabled", b"0"), Err(Errno::ERANGE));
        assert_eq!(s.read("user_api_enabled"), b"1\n");
        s.policy.lock().epochs[1] = u64::MAX;
        let before = s.read("allowed_algorithms");
        assert_eq!(
            s.update("allowed_algorithms", b"sha512"),
            Err(Errno::ERANGE)
        );
        assert_eq!(s.read("allowed_algorithms"), before);
        assert_eq!(s.policy.lock().epochs[0], 0);
    }
}
