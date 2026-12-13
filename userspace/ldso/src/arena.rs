//! Bounded loader-local storage. Each page has one bit per 64-byte block.
//! The startup path has no libc or thread pointer. Atomic claims also work
//! when a thread tears down TLS concurrently with another loader operation.
use super::*;

const PAGE: usize = 4096;
const BLOCK: usize = 64;
const PAGES: usize = 16;
#[repr(align(4096))]
struct Pool([u8; PAGES * PAGE]);
static mut POOL: Pool = Pool([0; PAGES * PAGE]);
static USED: [AtomicUsize; PAGES] = [const { AtomicUsize::new(0) }; PAGES];

fn base() -> *mut u8 {
    // SAFETY: no reference to the pool is formed. The bitmap grants
    // exclusive access to each disjoint region until release.
    unsafe { (&raw mut POOL.0).cast() }
}

fn mask(l: Layout) -> usize {
    usize::MAX >> (64 - l.size().div_ceil(BLOCK))
}

pub fn claim(l: Layout) -> Option<*mut u8> {
    if l.size() > PAGE || l.size() == 0 {
        return None;
    }
    let bits = mask(l);
    let step = l.align().div_ceil(BLOCK);
    for (page, word) in USED.iter().enumerate() {
        let mut used = word.load(Ordering::Relaxed);
        'retry: loop {
            let mut start = used.trailing_ones() as usize;
            while start < 64 {
                start = start.next_multiple_of(step);
                if start + l.size().div_ceil(BLOCK) > 64 {
                    break;
                }
                let claim = bits << start;
                let overlap = used & claim;
                if overlap != 0 {
                    start = 64 - overlap.leading_zeros() as usize;
                    continue;
                }
                match word.compare_exchange_weak(
                    used,
                    used | claim,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return Some(base().wrapping_add(page * PAGE + start * BLOCK)),
                    Err(new) => {
                        used = new;
                        continue 'retry;
                    }
                }
            }
            break;
        }
    }
    None
}

pub fn release(p: *mut u8, l: Layout) -> bool {
    let offset = p.addr().wrapping_sub(base().addr());
    if offset >= PAGES * PAGE {
        return false;
    }
    let bits = mask(l) << (offset % PAGE / BLOCK);
    USED[offset / PAGE].fetch_and(!bits, Ordering::Release);
    true
}
