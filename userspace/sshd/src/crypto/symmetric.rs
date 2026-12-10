//! OpenSSH ChaCha20-Poly1305 packet protection. The encrypted length uses
//! a separate key, and the authenticator covers both ciphertext regions.
use super::{Secret, equal};

pub const TAG_SIZE: usize = 16;

pub(super) use saeos_crypto::chacha20::legacy_block as block;
pub(super) use saeos_crypto::poly1305::authenticate as poly1305;

pub struct PacketKey(Secret<64>);

impl PacketKey {
    pub fn new(key: Secret<64>) -> Self {
        Self(key)
    }

    fn main_key(&self) -> &[u8; 32] {
        self.0.as_bytes()[..32].try_into().unwrap()
    }

    pub fn length(&self, sequence: u32, mut bytes: [u8; 4]) -> [u8; 4] {
        let length_key = self.0.as_bytes()[32..].try_into().unwrap();
        let pad = Secret::new(block(length_key, u64::from(sequence).to_be_bytes(), 0));
        for (byte, key) in bytes.iter_mut().zip(&pad.as_bytes()[..4]) {
            *byte ^= key;
        }
        bytes
    }

    fn tag(&self, sequence: u32, ciphertext: &[u8]) -> [u8; TAG_SIZE] {
        let key = Secret::new(block(self.main_key(), u64::from(sequence).to_be_bytes(), 0));
        poly1305(key.as_bytes()[..32].try_into().unwrap(), ciphertext)
    }

    fn crypt_body(&self, sequence: u32, body: &mut [u8]) {
        for (index, chunk) in body.chunks_mut(64).enumerate() {
            let pad = Secret::new(block(
                self.main_key(),
                u64::from(sequence).to_be_bytes(),
                1 + index as u64,
            ));
            for (byte, key) in chunk.iter_mut().zip(pad.as_bytes()) {
                *byte ^= key;
            }
        }
    }

    pub fn seal(&self, sequence: u32, packet: &mut [u8]) -> [u8; TAG_SIZE] {
        let length = self.length(sequence, packet[..4].try_into().unwrap());
        packet[..4].copy_from_slice(&length);
        self.crypt_body(sequence, &mut packet[4..]);
        self.tag(sequence, packet)
    }

    pub fn open(&self, sequence: u32, packet: &mut [u8], tag: &[u8]) -> bool {
        if !equal(&self.tag(sequence, packet), tag) {
            return false;
        }
        let length = self.length(sequence, packet[..4].try_into().unwrap());
        packet[..4].copy_from_slice(&length);
        self.crypt_body(sequence, &mut packet[4..]);
        true
    }
}
