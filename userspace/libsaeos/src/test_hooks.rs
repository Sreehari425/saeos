//! Deterministic fault injection, compiled only into dedicated test images.
use core::sync::atomic::{AtomicIsize, Ordering};

#[thread_local]
static mut ALLOCATION: Option<usize> = None;
#[thread_local]
static mut THREAD_STAGE: u8 = 0;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static MAPS: AtomicIsize = AtomicIsize::new(0);

/// Fail one allocation after `successful` allocation attempts on this thread.
pub fn fail_allocation_after(successful: usize) {
    unsafe { ALLOCATION = Some(successful) };
}
pub fn clear() {
    unsafe {
        ALLOCATION = None;
        THREAD_STAGE = 0;
    }
}
pub(crate) fn fail_allocation() -> bool {
    unsafe {
        match ALLOCATION {
            Some(0) => {
                ALLOCATION = None;
                true
            }
            Some(n) => {
                ALLOCATION = Some(n - 1);
                false
            }
            None => false,
        }
    }
}
pub fn fail_thread_stage(stage: u8) {
    unsafe {
        THREAD_STAGE = stage;
    }
}
pub(crate) fn thread_stage(stage: u8) -> bool {
    unsafe {
        if THREAD_STAGE == stage {
            THREAD_STAGE = 0;
            true
        } else {
            false
        }
    }
}
pub(crate) fn allocation(delta: isize) {
    LIVE.fetch_add(delta, Ordering::Relaxed);
}
pub(crate) fn mapping(delta: isize) {
    MAPS.fetch_add(delta, Ordering::Relaxed);
}
pub fn resources() -> (isize, isize) {
    (LIVE.load(Ordering::Relaxed), MAPS.load(Ordering::Relaxed))
}
