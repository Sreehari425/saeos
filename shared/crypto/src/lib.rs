//! Portable cryptographic primitives. No OS services or allocation.
#![no_std]

pub mod aead;
pub mod chacha20;
pub mod curve25519;
pub mod hkdf;
pub mod hmac;
pub mod poly1305;
pub mod sha256;
pub mod sha512;
pub use hmac::HmacSha256;
pub use sha256::Sha256;

/// Wipe owned buffers. This cannot erase compiler-generated copies or registers.
pub fn wipe<T: Copy + Default>(values: &mut [T]) {
    for value in values {
        // SAFETY: each destination is uniquely borrowed and aligned.
        unsafe { core::ptr::write_volatile(value, T::default()) };
    }
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

/// Secret bytes: deliberately neither Copy, Clone nor Debug.
///
/// ```compile_fail
/// let secret = saeos_crypto::Secret::new([1u8; 32]);
/// println!("{:?}", secret);
/// ```
/// ```compile_fail
/// let secret = saeos_crypto::Secret::new([1u8; 32]);
/// let copied = secret;
/// let duplicated = secret;
/// ```
/// ```compile_fail
/// let secret = saeos_crypto::Secret::new([1u8; 32]);
/// let cloned = secret.clone();
/// ```
/// ```compile_fail
/// let secret = saeos_crypto::Secret::new([1u8; 32]);
/// let private = secret.0;
/// ```
pub struct Secret<const N: usize>([u8; N]);
impl<const N: usize> Secret<N> {
    pub fn new(bytes: [u8; N]) -> Self {
        Self(bytes)
    }
    pub fn as_bytes(&self) -> &[u8; N] {
        &self.0
    }
    pub fn as_mut_bytes(&mut self) -> &mut [u8; N] {
        &mut self.0
    }
}
impl<const N: usize> Drop for Secret<N> {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// Equal-length comparison without data-dependent early exits.
/// Lengths are public. Source-level structure is not a compiler timing guarantee.
pub fn equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    core::hint::black_box(left.iter().zip(right).fold(0u8, |d, (l, r)| d | (l ^ r))) == 0
}

#[derive(Debug, PartialEq, Eq)]
pub struct AuthenticationError;
