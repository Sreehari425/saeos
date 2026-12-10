//! HMAC-SHA-256, including RFC 2104 long-key normalization.
use crate::{AuthenticationError, Secret, Sha256, equal};

pub struct HmacSha256 {
    inner: Sha256,
    outer: Sha256,
}
impl HmacSha256 {
    pub fn new(key: &[u8]) -> Self {
        let mut normalized = Secret::new([0u8; 64]);
        if key.len() > 64 {
            let mut hash = Sha256::new();
            hash.update(key);
            let digest = Secret::new(hash.finish());
            normalized.as_mut_bytes()[..32].copy_from_slice(digest.as_bytes());
        } else {
            normalized.as_mut_bytes()[..key.len()].copy_from_slice(key);
        }
        for byte in normalized.as_mut_bytes() {
            *byte ^= 0x36;
        }
        let mut inner = Sha256::new();
        inner.update(normalized.as_bytes());
        for byte in normalized.as_mut_bytes() {
            *byte ^= 0x36 ^ 0x5c;
        }
        let mut outer = Sha256::new();
        outer.update(normalized.as_bytes());
        Self { inner, outer }
    }
    pub fn try_update(&mut self, bytes: &[u8]) -> Result<(), crate::sha256::MessageTooLong> {
        self.inner.try_update(bytes)
    }
    pub fn update(&mut self, bytes: &[u8]) {
        self.inner.update(bytes);
    }
    pub fn finish(mut self) -> [u8; 32] {
        let digest = Secret::new(self.inner.finish());
        self.outer.update(digest.as_bytes());
        self.outer.finish()
    }
    /// Full-size tags only; truncated authentication is not inferred.
    /// ```compile_fail
    /// saeos_crypto::HmacSha256::new(b"key").verify(&[0u8; 31]);
    /// ```
    pub fn verify(self, expected: &[u8; 32]) -> Result<(), AuthenticationError> {
        let actual = Secret::new(self.finish());
        if equal(actual.as_bytes(), expected) {
            Ok(())
        } else {
            Err(AuthenticationError)
        }
    }
}

pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = HmacSha256::new(key);
    for part in parts {
        mac.update(part);
    }
    mac.finish()
}
