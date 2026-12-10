//! In-place AEAD with fixed 96-bit nonces and 128-bit tags.
//! Encryption callers must ensure nonce uniqueness for each key, across all
//! sessions and protocols. This API does not maintain a nonce registry.
use crate::chacha20::ietf_block;
use crate::poly1305::Poly1305;
use crate::{Secret, equal};
mod aes_gcm;
pub use aes_gcm::Aes128Gcm;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidLength,
    AuthenticationFailed,
}
pub type Nonce = [u8; 12];
pub type Tag = [u8; 16];
pub struct ChaCha20Poly1305 {
    key: Secret<32>,
}
impl ChaCha20Poly1305 {
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            key: Secret::new(*key),
        }
    }
    pub fn seal_in_place(&self, nonce: &Nonce, aad: &[u8], data: &mut [u8]) -> Result<Tag, Error> {
        chacha_lengths(aad.len() as u64, data.len() as u64)?;
        self.crypt(nonce, data);
        Ok(self.tag(nonce, aad, data))
    }
    /// On any error data remains ciphertext; no unauthenticated plaintext is released.
    pub fn open_in_place(
        &self,
        nonce: &Nonce,
        aad: &[u8],
        data: &mut [u8],
        tag: &Tag,
    ) -> Result<(), Error> {
        chacha_lengths(aad.len() as u64, data.len() as u64)?;
        let expected = Secret::new(self.tag(nonce, aad, data));
        if !equal(&expected.0, tag) {
            return Err(Error::AuthenticationFailed);
        }
        self.crypt(nonce, data);
        Ok(())
    }
    fn crypt(&self, nonce: &Nonce, data: &mut [u8]) {
        for (index, chunk) in data.chunks_mut(64).enumerate() {
            let block = Secret::new(ietf_block(&self.key.0, nonce, 1 + index as u32));
            for (byte, key) in chunk.iter_mut().zip(&block.0) {
                *byte ^= key;
            }
        }
    }
    fn tag(&self, nonce: &Nonce, aad: &[u8], ciphertext: &[u8]) -> Tag {
        let block = Secret::new(ietf_block(&self.key.0, nonce, 0));
        let mut poly = Poly1305::new(block.0[..32].try_into().unwrap());
        poly.update(aad);
        poly.pad16();
        poly.update(ciphertext);
        poly.pad16();
        poly.update(&(aad.len() as u64).to_le_bytes());
        poly.update(&(ciphertext.len() as u64).to_le_bytes());
        poly.finish()
    }
}
fn chacha_lengths(_aad: u64, data: u64) -> Result<(), Error> {
    if data > u32::MAX as u64 * 64 {
        Err(Error::InvalidLength)
    } else {
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chacha_counter_boundary() {
        assert_eq!(chacha_lengths(u64::MAX, u32::MAX as u64 * 64), Ok(()));
        assert_eq!(
            chacha_lengths(0, u32::MAX as u64 * 64 + 1),
            Err(Error::InvalidLength)
        );
    }
}
