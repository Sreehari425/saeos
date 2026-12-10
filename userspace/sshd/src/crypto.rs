//! Fixed cryptographic primitives for the SSH transport.
use saeos_crypto::curve25519;
use saeos_crypto::sha256;
#[cfg(test)]
use saeos_crypto::sha512;
#[path = "crypto/symmetric.rs"]
mod symmetric;

pub use curve25519::{SigningKey, verify, x25519, x25519_public};
pub use symmetric::{PacketKey, TAG_SIZE};

pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut state = sha256::Sha256::new();
    for part in parts {
        state.update(part);
    }
    state.finish()
}

pub use saeos_crypto::{Secret, equal, wipe};

#[cfg(test)]
#[path = "crypto/tests.rs"]
mod tests;
