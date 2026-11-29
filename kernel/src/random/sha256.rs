//! HMAC-SHA-256 for the kernel entropy pool.

use super::{Secret, wipe};

#[path = "../../../shared/crypto/sha256.rs"]
mod compression;
use compression::BLOCK_SIZE;
pub(super) use compression::Sha256;

/// HMAC for the fixed 32-byte key used by HMAC_DRBG.
pub(super) fn hmac(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let mut pad = Secret([0x36; BLOCK_SIZE]);
    for (byte, key) in pad.0.iter_mut().zip(key) {
        *byte ^= key;
    }
    let mut inner = Sha256::new();
    inner.update(&pad.0);
    for part in parts {
        inner.update(part);
    }
    let inner_digest = Secret(inner.finish());

    // Switch the block from key XOR ipad to key XOR opad.
    for byte in &mut pad.0 {
        *byte ^= 0x36 ^ 0x5c;
    }
    let mut outer = Sha256::new();
    outer.update(&pad.0);
    outer.update(&inner_digest.0);
    outer.finish()
}
