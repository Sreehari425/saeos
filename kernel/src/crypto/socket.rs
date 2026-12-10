//! Algorithm configuration descriptors and independent hash/AEAD sessions.
use super::policy::{Algorithm, Charge, Service, Stamp};
use crate::fs::credentials::Permissions;
use crate::fs::inode::{Inode, InodeKind, Stat};
use crate::fs::lock::Mutex;
use crate::fs::{Errno, FsResult};
use alloc::{sync::Arc, vec::Vec};
use core::any::Any;
use saeos_crypto::aead::{Aes128Gcm, ChaCha20Poly1305, Error as AeadError};
use saeos_crypto::{HmacSha256, Sha256, sha512::Sha512, wipe};

pub struct Buffer {
    pub bytes: Vec<u8>,
    _charge: Charge,
}
impl Buffer {
    pub fn new(service: &Arc<Service>, len: usize) -> FsResult<Self> {
        let charge = service.charge(len, false)?;
        service.allocation()?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
        bytes.resize(len, 0);
        Ok(Self {
            bytes,
            _charge: charge,
        })
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        wipe(&mut self.bytes);
    }
}
enum Hash {
    Sha256(Sha256),
    Hmac(HmacSha256),
    Sha512(Sha512),
}
impl Hash {
    fn new(a: Algorithm, key: Option<&Buffer>) -> FsResult<Self> {
        Ok(match a {
            Algorithm::Sha256 => Self::Sha256(Sha256::new()),
            Algorithm::Sha512 => Self::Sha512(Sha512::new()),
            Algorithm::HmacSha256 => Self::Hmac(HmacSha256::new(&key.ok_or(Errno::ENOKEY)?.bytes)),
            _ => return Err(Errno::EOPNOTSUPP),
        })
    }
    fn update(&mut self, data: &[u8]) -> FsResult<()> {
        match self {
            Self::Sha256(h) => h.try_update(data),
            Self::Hmac(h) => h.try_update(data),
            Self::Sha512(h) => h.try_update(data),
        }
        .map_err(|_| Errno::ERANGE)
    }
    fn finish(self) -> Digest {
        let mut digest = Digest {
            bytes: [0; 64],
            len: 32,
        };
        match self {
            Self::Sha256(h) => digest.bytes[..32].copy_from_slice(&h.finish()),
            Self::Hmac(h) => digest.bytes[..32].copy_from_slice(&h.finish()),
            Self::Sha512(h) => {
                digest.bytes = h.finish();
                digest.len = 64;
            }
        }
        digest
    }
}
struct Digest {
    bytes: [u8; 64],
    len: usize,
}
impl Drop for Digest {
    fn drop(&mut self) {
        wipe(&mut self.bytes);
    }
}
// Fixed inline state avoids an extra fallible allocation on every hash reset.
#[allow(clippy::large_enum_variant)]
enum State {
    Parent {
        algorithm: Option<Algorithm>,
        stamp: Stamp,
        key: Option<Arc<Buffer>>,
        accepted: bool,
    },
    Aead {
        algorithm: Algorithm,
        stamp: Stamp,
        key: Arc<Buffer>,
        pending: Option<Request>,
    },
    Operation {
        algorithm: Algorithm,
        stamp: Stamp,
        key: Option<Arc<Buffer>>,
        hash: Option<Hash>,
        result: Option<Digest>,
    },
}
pub struct Socket {
    pub service: Arc<Service>,
    state: Mutex<State>,
    _charge: Charge,
}
impl Socket {
    pub fn new(service: Arc<Service>) -> FsResult<Arc<Self>> {
        let stamp = service.create_stamp()?;
        let charge = service.charge(8192, true)?;
        service.allocation()?;
        Arc::try_new(Self {
            service,
            state: Mutex::new(State::Parent {
                algorithm: None,
                stamp,
                key: None,
                accepted: false,
            }),
            _charge: charge,
        })
        .map_err(|_| Errno::ENOMEM)
    }
    pub fn bind(&self, kind: &str, name: &str) -> FsResult<()> {
        let mut state = self.state.lock();
        let State::Parent {
            algorithm, stamp, ..
        } = &mut *state
        else {
            return Err(Errno::EOPNOTSUPP);
        };
        self.service.check(*stamp)?;
        if algorithm.is_some() {
            return Err(Errno::EINVAL);
        }
        let selected = Algorithm::lookup(name)?;
        if kind != selected.kind() {
            return Err(Errno::ENOENT);
        }
        *stamp = self.service.bind_stamp(*stamp, selected)?;
        *algorithm = Some(selected);
        Ok(())
    }
    pub fn set_key(&self, bytes: &[u8]) -> FsResult<()> {
        if bytes.len() > 4096 {
            return Err(Errno::E2BIG);
        }
        let mut state = self.state.lock();
        let State::Parent {
            algorithm,
            stamp,
            key,
            accepted,
        } = &mut *state
        else {
            return Err(Errno::EOPNOTSUPP);
        };
        self.service.check(*stamp)?;
        if *accepted {
            return Err(Errno::EBUSY);
        }
        let a = algorithm.ok_or(Errno::EOPNOTSUPP)?;
        if let Some(size) = a.key_size() {
            if bytes.len() != size {
                return Err(Errno::EINVAL);
            }
        } else if a != Algorithm::HmacSha256 {
            return Err(Errno::EOPNOTSUPP);
        }
        let mut owned = Buffer::new(&self.service, bytes.len())?;
        owned.bytes.copy_from_slice(bytes);
        *key = Some(Arc::try_new(owned).map_err(|_| Errno::ENOMEM)?);
        Ok(())
    }
    pub fn accept<T>(&self, install: impl FnOnce(Arc<Socket>) -> FsResult<T>) -> FsResult<T> {
        let mut state = self.state.lock();
        let State::Parent {
            algorithm: Some(algorithm),
            stamp,
            key,
            accepted,
        } = &mut *state
        else {
            return Err(Errno::EOPNOTSUPP);
        };
        self.service.check(*stamp)?;
        let operation = if algorithm.is_aead() {
            State::Aead {
                algorithm: *algorithm,
                stamp: *stamp,
                key: key.clone().ok_or(Errno::ENOKEY)?,
                pending: None,
            }
        } else {
            State::Operation {
                algorithm: *algorithm,
                stamp: *stamp,
                key: key.clone(),
                hash: Some(Hash::new(*algorithm, key.as_deref())?),
                result: None,
            }
        };
        let charge = self.service.charge(8192, true)?;
        self.service.allocation()?;
        let child = Arc::try_new(Self {
            service: self.service.clone(),
            state: Mutex::new(operation),
            _charge: charge,
        })
        .map_err(|_| Errno::ENOMEM)?;
        let result = install(child)?;
        *accepted = true;
        Ok(result)
    }
    pub fn send(&self, bytes: &[u8], more: bool) -> FsResult<usize> {
        let mut state = self.state.lock();
        let State::Operation {
            algorithm,
            stamp,
            key,
            hash,
            result,
        } = &mut *state
        else {
            return Err(Errno::EOPNOTSUPP);
        };
        self.service.check(*stamp)?;
        if bytes.len() > self.service.request_limit() {
            return Err(Errno::EMSGSIZE);
        }
        if hash.is_none() {
            *hash = Some(Hash::new(*algorithm, key.as_deref())?);
        }
        hash.as_mut().unwrap().update(bytes)?;
        *result = None;
        if !more {
            *result = Some(hash.take().unwrap().finish());
        }
        Ok(bytes.len())
    }
    /// A failed delivery leaves the computed digest available for retry.
    pub fn receive<T>(&self, deliver: impl FnOnce(&[u8]) -> FsResult<T>) -> FsResult<T> {
        let mut state = self.state.lock();
        let State::Operation {
            algorithm,
            stamp,
            key,
            hash,
            result,
        } = &mut *state
        else {
            return Err(Errno::EOPNOTSUPP);
        };
        self.service.check(*stamp)?;
        if result.is_none() {
            let hash = match hash.take() {
                Some(h) => h,
                None => Hash::new(*algorithm, key.as_deref())?,
            };
            *result = Some(hash.finish());
        }
        let digest = result.as_ref().unwrap();
        let delivered = deliver(&digest.bytes[..digest.len])?;
        *result = None;
        Ok(delivered)
    }
    pub fn is_aead(&self) -> bool {
        match &*self.state.lock() {
            State::Aead { .. } => true,
            State::Parent {
                algorithm: Some(a), ..
            } => a.is_aead(),
            _ => false,
        }
    }
    pub fn set_authsize(&self, size: usize) -> FsResult<()> {
        let state = self.state.lock();
        let State::Parent {
            algorithm,
            stamp,
            accepted,
            ..
        } = &*state
        else {
            return Err(Errno::EOPNOTSUPP);
        };
        self.service.check(*stamp)?;
        if *accepted {
            return Err(Errno::EBUSY);
        }
        if !algorithm.is_some_and(Algorithm::is_aead) {
            return Err(Errno::EOPNOTSUPP);
        }
        if size != 16 {
            return Err(Errno::EINVAL);
        }
        Ok(())
    }
    pub fn send_aead(&self, params: Parameters, input: Buffer) -> FsResult<usize> {
        let mut state = self.state.lock();
        let State::Aead { stamp, pending, .. } = &mut *state else {
            return Err(Errno::EOPNOTSUPP);
        };
        self.service.check(*stamp)?;
        if pending.is_some() {
            return Err(Errno::EBUSY);
        }
        let len = input.bytes.len();
        if len > self.service.request_limit() {
            return Err(Errno::EMSGSIZE);
        }
        let payload = len.checked_sub(params.assoc).ok_or(Errno::EINVAL)?;
        if !params.encrypt && payload < 16 {
            return Err(Errno::EINVAL);
        }
        let capacity = if params.encrypt {
            len.checked_add(16).ok_or(Errno::EMSGSIZE)?
        } else {
            len
        };
        let mut data = Buffer::new(&self.service, capacity)?;
        data.bytes[..len].copy_from_slice(&input.bytes);
        *pending = Some(Request {
            params,
            data,
            input_len: len,
            computed: false,
        });
        Ok(len)
    }
    /// Full-record receive. No pending request returns EAGAIN; short capacity
    /// leaves the request uncomputed. Failed copies retain the computed output.
    pub fn receive_aead<T>(
        &self,
        capacity: usize,
        deliver: impl FnOnce(&[u8]) -> FsResult<T>,
    ) -> FsResult<T> {
        let mut state = self.state.lock();
        let State::Aead {
            algorithm,
            stamp,
            key,
            pending,
        } = &mut *state
        else {
            return Err(Errno::EOPNOTSUPP);
        };
        self.service.check(*stamp)?;
        let request = pending.as_mut().ok_or(Errno::EAGAIN)?;
        let size = if request.params.encrypt {
            request.input_len + 16
        } else {
            request.input_len - 16
        };
        if capacity < size {
            return Err(Errno::EMSGSIZE);
        }
        if !request.computed
            && let Err(error) = request.compute(*algorithm, &key.bytes)
        {
            if error == Errno::EBADMSG {
                *pending = None;
            }
            return Err(error);
        }
        let result = deliver(&request.data.bytes)?;
        *pending = None;
        Ok(result)
    }
    pub fn allowed(&self) -> bool {
        let state = self.state.lock();
        let stamp = match &*state {
            State::Parent { stamp, .. }
            | State::Operation { stamp, .. }
            | State::Aead { stamp, .. } => *stamp,
        };
        self.service.check(stamp).is_ok()
    }
}
impl Inode for Socket {
    fn stat(&self) -> Stat {
        Stat {
            ino: 0,
            fs_id: 0,
            kind: InodeKind::Socket,
            size: 0,
            nlink: 1,
            mtime_ns: 0,
            permissions: Permissions::root(0o666),
        }
    }
    fn seekable(&self) -> bool {
        false
    }
    fn supports_nonblocking(&self) -> bool {
        true
    }
    fn poll_events(&self) -> i16 {
        use crate::fs::readiness::*;
        if !self.allowed() {
            return POLLERR;
        }
        // Hash receives can always finalize the current (possibly empty) input.
        let state = self.state.lock();
        match &*state {
            State::Operation { .. } => POLLIN | POLLOUT,
            State::Aead { pending, .. } => {
                if pending.is_some() {
                    POLLIN
                } else {
                    POLLOUT
                }
            }
            State::Parent { .. } => 0,
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Metadata for one complete IETF AEAD request. Nonce uniqueness is caller-owned.
#[derive(Clone, Copy)]
pub struct Parameters {
    pub nonce: [u8; 12],
    pub assoc: usize,
    pub encrypt: bool,
}
struct Request {
    params: Parameters,
    data: Buffer,
    input_len: usize,
    computed: bool,
}
impl Request {
    fn compute(&mut self, algorithm: Algorithm, key: &[u8]) -> FsResult<()> {
        let end = if self.params.encrypt {
            self.input_len
        } else {
            self.input_len - 16
        };
        let (aad, rest) = self.data.bytes.split_at_mut(self.params.assoc);
        let payload_len = end - self.params.assoc;
        let (payload, tail) = rest.split_at_mut(payload_len);
        let nonce = &self.params.nonce;
        let result = if self.params.encrypt {
            let tag = match algorithm {
                Algorithm::ChaCha20Poly1305 => {
                    ChaCha20Poly1305::new(key.try_into().map_err(|_| Errno::EINVAL)?)
                        .seal_in_place(nonce, aad, payload)
                }
                Algorithm::Aes128Gcm => Aes128Gcm::new(key.try_into().map_err(|_| Errno::EINVAL)?)
                    .seal_in_place(nonce, aad, payload),
                _ => return Err(Errno::EOPNOTSUPP),
            };
            tag.map(|tag| tail[..16].copy_from_slice(&tag))
        } else {
            let tag = saeos_crypto::Secret::new(tail[..16].try_into().unwrap());
            match algorithm {
                Algorithm::ChaCha20Poly1305 => ChaCha20Poly1305::new(
                    key.try_into().map_err(|_| Errno::EINVAL)?,
                )
                .open_in_place(nonce, aad, payload, tag.as_bytes()),
                Algorithm::Aes128Gcm => Aes128Gcm::new(key.try_into().map_err(|_| Errno::EINVAL)?)
                    .open_in_place(nonce, aad, payload, tag.as_bytes()),
                _ => return Err(Errno::EOPNOTSUPP),
            }
        };
        result.map_err(|e| match e {
            AeadError::AuthenticationFailed => Errno::EBADMSG,
            AeadError::InvalidLength => Errno::EMSGSIZE,
        })?;
        if !self.params.encrypt {
            wipe(tail);
            self.data.bytes.truncate(end);
        }
        self.computed = true;
        Ok(())
    }
}
