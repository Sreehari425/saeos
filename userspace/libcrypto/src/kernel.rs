//! Explicit kernel-executed hashing. Policy failures never trigger a fallback.
use libsaeos::errno::check;
use libsaeos::{Errno, Result, raw};
struct Fd(u32);
impl Drop for Fd {
    fn drop(&mut self) {
        raw::close(self.0);
    }
}
fn call(number: u64, args: [u64; 6]) -> Result<u64> {
    // SAFETY: callers keep each referenced record/buffer alive for the call.
    check(unsafe { raw::syscall6(number, args) })
}
pub struct HashSession {
    fd: Fd,
    len: usize,
}
pub struct Digest {
    bytes: [u8; 64],
    len: usize,
}
impl Digest {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}
impl Drop for Digest {
    fn drop(&mut self) {
        saeos_crypto::wipe(&mut self.bytes);
    }
}
impl HashSession {
    pub fn sha256() -> Result<Self> {
        Self::open("sha256", None, 32)
    }
    pub fn sha512() -> Result<Self> {
        Self::open("sha512", None, 64)
    }
    pub fn hmac_sha256(key: &[u8]) -> Result<Self> {
        Self::open("hmac(sha256)", Some(key), 32)
    }
    fn open(name: &str, key: Option<&[u8]>, len: usize) -> Result<Self> {
        let parent = Fd(call(raw::nr::SOCKET, [38, 5 | 0x80000, 0, 0, 0, 0])? as u32);
        let mut address = [0u8; 88];
        address[..2].copy_from_slice(&38u16.to_le_bytes());
        address[2..6].copy_from_slice(b"hash");
        address[24..24 + name.len()].copy_from_slice(name.as_bytes());
        call(
            raw::nr::BIND,
            [parent.0 as u64, address.as_ptr() as u64, 88, 0, 0, 0],
        )?;
        if let Some(key) = key {
            call(
                raw::nr::SETSOCKOPT,
                [
                    parent.0 as u64,
                    279,
                    1,
                    key.as_ptr() as u64,
                    key.len() as u64,
                    0,
                ],
            )?;
        }
        let fd = Fd(call(raw::nr::ACCEPT4, [parent.0 as u64, 0, 0, 0x80000, 0, 0])? as u32);
        Ok(Self { fd, len })
    }
    pub fn fd(&self) -> u32 {
        self.fd.0
    }
    pub fn update(&mut self, input: &[u8]) -> Result<()> {
        let iov = [input.as_ptr() as u64, input.len() as u64];
        let header = [0u64, 0, iov.as_ptr() as u64, 1, 0, 0, 0];
        let sent = call(
            raw::nr::SENDMSG,
            [self.fd.0 as u64, header.as_ptr() as u64, 0x8000, 0, 0, 0],
        )?;
        if sent != input.len() as u64 {
            return Err(Errno::EIO);
        }
        Ok(())
    }
    /// Finalize and reset for another message. Empty messages are supported.
    pub fn finish(&mut self) -> Result<Digest> {
        let mut digest = Digest {
            bytes: [0; 64],
            len: self.len,
        };
        let n = check(raw::read(self.fd.0, &mut digest.bytes[..self.len]))?;
        if n != self.len as u64 {
            return Err(Errno::EIO);
        }
        Ok(digest)
    }
}

/// Kernel-executed AEAD with explicit nonce ownership. Callers must never reuse
/// a nonce under the same key, including across independent sessions.
pub struct AeadSession {
    fd: Fd,
}
struct Scratch(alloc::vec::Vec<u8>);
impl Drop for Scratch {
    fn drop(&mut self) {
        saeos_crypto::wipe(&mut self.0);
    }
}
impl AeadSession {
    pub fn chacha20_poly1305(key: &[u8; 32]) -> Result<Self> {
        Self::open("rfc7539(chacha20,poly1305)", key)
    }
    pub fn aes128_gcm(key: &[u8; 16]) -> Result<Self> {
        Self::open("gcm(aes)", key)
    }
    fn open(name: &str, key: &[u8]) -> Result<Self> {
        let parent = Fd(call(raw::nr::SOCKET, [38, 5 | 0x80000 | 0x800, 0, 0, 0, 0])? as u32);
        let mut address = [0u8; 88];
        address[..2].copy_from_slice(&38u16.to_le_bytes());
        address[2..6].copy_from_slice(b"aead");
        address[24..24 + name.len()].copy_from_slice(name.as_bytes());
        call(
            raw::nr::BIND,
            [parent.0 as u64, address.as_ptr() as u64, 88, 0, 0, 0],
        )?;
        call(
            raw::nr::SETSOCKOPT,
            [
                parent.0 as u64,
                279,
                1,
                key.as_ptr() as u64,
                key.len() as u64,
                0,
            ],
        )?;
        call(raw::nr::SETSOCKOPT, [parent.0 as u64, 279, 5, 0, 16, 0])?;
        let fd = Fd(call(
            raw::nr::ACCEPT4,
            [parent.0 as u64, 0, 0, 0x80000 | 0x800, 0, 0],
        )? as u32);
        Ok(Self { fd })
    }
    pub fn fd(&self) -> u32 {
        self.fd.0
    }
    /// Output is ciphertext followed by the 16-byte tag; AAD is not returned.
    pub fn seal(
        &mut self,
        nonce: &[u8; 12],
        aad: &[u8],
        plaintext: &[u8],
        output: &mut [u8],
    ) -> Result<usize> {
        self.request(true, nonce, aad, plaintext, output)
    }
    /// No caller output is modified on authentication failure.
    pub fn open_record(
        &mut self,
        nonce: &[u8; 12],
        aad: &[u8],
        ciphertext_and_tag: &[u8],
        output: &mut [u8],
    ) -> Result<usize> {
        self.request(false, nonce, aad, ciphertext_and_tag, output)
    }
    fn request(
        &mut self,
        encrypt: bool,
        nonce: &[u8; 12],
        aad: &[u8],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<usize> {
        let length = if encrypt {
            input.len().checked_add(16)
        } else {
            input.len().checked_sub(16)
        }
        .ok_or(Errno::EINVAL)?;
        if output.len() < length {
            return Err(Errno::EMSGSIZE);
        }
        let assoc = u32::try_from(aad.len()).map_err(|_| Errno::EMSGSIZE)?;
        let size = aad.len().checked_add(length).ok_or(Errno::EMSGSIZE)?;
        let mut result = Scratch(alloc::vec::Vec::new());
        result
            .0
            .try_reserve_exact(size)
            .map_err(|_| Errno::ENOMEM)?;
        result.0.resize(size, 0);
        let mut control = [0u8; 80];
        for (offset, len, kind) in [(0, 20u64, 3u32), (24, 32, 2), (56, 20, 4)] {
            control[offset..offset + 8].copy_from_slice(&len.to_le_bytes());
            control[offset + 8..offset + 12].copy_from_slice(&279u32.to_le_bytes());
            control[offset + 12..offset + 16].copy_from_slice(&kind.to_le_bytes());
        }
        control[16..20].copy_from_slice(&u32::from(encrypt).to_le_bytes());
        control[40..44].copy_from_slice(&12u32.to_le_bytes());
        control[44..56].copy_from_slice(nonce);
        control[72..76].copy_from_slice(&assoc.to_le_bytes());
        let iov = [
            [aad.as_ptr() as u64, aad.len() as u64],
            [input.as_ptr() as u64, input.len() as u64],
        ];
        let header = [
            0u64,
            0,
            iov.as_ptr() as u64,
            2,
            control.as_ptr() as u64,
            80,
            0,
        ];
        let n = call(
            raw::nr::SENDMSG,
            [self.fd.0 as u64, header.as_ptr() as u64, 0, 0, 0, 0],
        )?;
        if n != aad.len().checked_add(input.len()).ok_or(Errno::EMSGSIZE)? as u64 {
            return Err(Errno::EIO);
        }
        let out = [result.0.as_mut_ptr() as u64, size as u64];
        let mut reply = [0u64, 0, out.as_ptr() as u64, 1, 0, 0, 0];
        let n = call(
            raw::nr::RECVMSG,
            [self.fd.0 as u64, reply.as_mut_ptr() as u64, 0, 0, 0, 0],
        )?;
        if n != size as u64 {
            return Err(Errno::EIO);
        }
        output[..length].copy_from_slice(&result.0[aad.len()..]);
        Ok(length)
    }
}
