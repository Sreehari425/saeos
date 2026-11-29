//! Wipe the storage we own before it can be reused.

use core::ptr;
use core::sync::atomic::{Ordering, compiler_fence};

#[inline(never)]
pub(super) fn wipe<T: Copy + Default>(values: &mut [T]) {
    for value in values {
        // SAFETY: each exclusive reference points to a live initialized value.
        // Both instantiations (u8 and u64) have zero as their default.
        unsafe { ptr::write_volatile(value, T::default()) };
    }
    compiler_fence(Ordering::SeqCst);
}

pub(crate) struct SecretArray<T: Copy + Default, const N: usize>(pub [T; N]);

impl<T: Copy + Default, const N: usize> Drop for SecretArray<T, N> {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}
