//! Fixed cryptographic primitives for the SSH transport.
#[path = "crypto/curve25519.rs"]
mod curve25519;
#[path = "../../../shared/crypto/sha256.rs"]
mod sha256;
#[path = "crypto/sha512.rs"]
mod sha512;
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

pub fn wipe<T: Copy + Default>(values: &mut [T]) {
    for value in values {
        // SAFETY: The destination is a live, uniquely borrowed element.
        unsafe { core::ptr::write_volatile(value, T::default()) };
    }
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

pub struct Secret<const N: usize>(pub [u8; N]);

impl<const N: usize> Drop for Secret<N> {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// Compare equal-length byte strings without an early exit.
pub fn equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let difference = left
        .iter()
        .zip(right)
        .fold(0, |diff, (l, r)| diff | (l ^ r));
    core::hint::black_box(difference) == 0
}

#[cfg(test)]
#[path = "crypto/tests.rs"]
mod tests;
