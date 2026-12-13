//! Unified reclaimable write-back cache layer for on-disk filesystems.
//!
//! Combines:
//! - [`BlockCache`]: sharded 4 KiB metadata block cache with LBA-sorted coalesced writeback.
//! - [`PageCache`]: sharded 4 KiB file page cache shared with `mmap` and demand-paged `execve`.
//! - Global CLOCK reclaim hooked into `mm::frame` and background writeback worker.

pub mod block_cache;
pub mod frame_pool;
pub mod page_cache;

pub use block_cache::BlockCache;
pub use frame_pool::{CACHE_PAGE_SIZE, CacheFrame};
pub use page_cache::{CachedPage, PageCache};

use crate::fs::errno::FsResult;
use crate::fs::lock::Mutex;
use alloc::sync::Weak;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub static CACHED_PAGES: AtomicUsize = AtomicUsize::new(0);
pub static DIRTY_PAGES: AtomicUsize = AtomicUsize::new(0);
pub static CACHE_HITS: AtomicU64 = AtomicU64::new(0);
pub static CACHE_MISSES: AtomicU64 = AtomicU64::new(0);
pub static WRITEBACK_BATCHES: AtomicU64 = AtomicU64::new(0);
pub static RECLAIMED_PAGES: AtomicU64 = AtomicU64::new(0);
pub static DIRTY_THROTTLES: AtomicU64 = AtomicU64::new(0);

/// Usable physical frames reported at boot (defaults to 256 MiB in host tests).
static USABLE_FRAMES: AtomicUsize = AtomicUsize::new(65_536);

/// Configure the cache memory budget from usable physical RAM frames.
pub fn init_memory_budget(usable_frames: usize) {
    USABLE_FRAMES.store(usable_frames.max(4096), Ordering::Release);
}

pub fn usable_frames() -> usize {
    USABLE_FRAMES.load(Ordering::Acquire)
}

/// Recommended max resident entries for a filesystem's `PageCache`.
/// Capped to keep per-entry `Arc<CachedPage>` metadata comfortably inside the
/// kernel's 10 MiB small-object heap while still caching 64 MiB of hot file data.
pub fn recommended_page_cache_entries() -> usize {
    (usable_frames() / 4).clamp(2_048, 16_384)
}

/// Recommended max resident entries for a filesystem's `BlockCache` (up to 16 MiB).
pub fn recommended_block_cache_entries() -> usize {
    (usable_frames() / 16).clamp(512, 4_096)
}

/// Background writeback wake threshold: 25% of page-cache budget.
pub fn dirty_bg_limit() -> usize {
    (recommended_page_cache_entries() / 4).max(256)
}

/// Synchronous writer throttle threshold: 50% of page-cache budget so at least
/// half of cached pages remain clean and immediately evictable.
pub fn dirty_throttle_limit() -> usize {
    (recommended_page_cache_entries() / 2).max(512)
}

/// Called on file write paths to keep dirty pages bounded so `mm::frame` always
/// has clean reclaimable pages and never OOMs during large write bursts.
pub fn balance_dirty_pages() {
    let dirty = DIRTY_PAGES.load(Ordering::Relaxed);
    if dirty < dirty_bg_limit() {
        return;
    }
    let throttle = dirty_throttle_limit();
    if dirty >= throttle {
        DIRTY_THROTTLES.fetch_add(1, Ordering::Relaxed);
        let target = throttle * 4 / 5;
        for _ in 0..8 {
            if DIRTY_PAGES.load(Ordering::Acquire) <= target {
                break;
            }
            if writeback_all() == 0 {
                break;
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CacheStats {
    pub cached_pages: usize,
    pub dirty_pages: usize,
    pub hits: u64,
    pub misses: u64,
    pub writeback_batches: u64,
    pub reclaimed_pages: u64,
}

pub fn stats() -> CacheStats {
    CacheStats {
        cached_pages: CACHED_PAGES.load(Ordering::Relaxed),
        dirty_pages: DIRTY_PAGES.load(Ordering::Relaxed),
        hits: CACHE_HITS.load(Ordering::Relaxed),
        misses: CACHE_MISSES.load(Ordering::Relaxed),
        writeback_batches: WRITEBACK_BATCHES.load(Ordering::Relaxed),
        reclaimed_pages: RECLAIMED_PAGES.load(Ordering::Relaxed),
    }
}

/// Implemented by mounted on-disk filesystems to participate in global frame
/// reclaim and periodic background writeback.
pub trait CacheParticipant: Send + Sync {
    /// Reclaim up to `target` clean, unmapped frames. Must be non-blocking
    /// (`try_lock`-only) because it is invoked from frame allocation.
    fn reclaim_clean(&self, target: usize) -> usize;

    /// Flush dirty pages/metadata to disk (called from background writeback task).
    fn writeback_dirty(&self) -> FsResult<usize>;
}

static PARTICIPANTS: Mutex<Vec<Weak<dyn CacheParticipant>>> = Mutex::new(Vec::new());

pub fn register_participant(participant: Weak<dyn CacheParticipant>) {
    let mut list = PARTICIPANTS.lock();
    list.retain(|w| w.strong_count() > 0);
    list.push(participant);
}

/// Non-blocking clean-frame reclaim invoked by `mm::frame` under memory pressure.
pub fn reclaim() -> bool {
    let Some(list) = PARTICIPANTS.try_lock() else {
        return false;
    };
    for weak in list.iter() {
        if let Some(p) = weak.upgrade()
            && p.reclaim_clean(1) > 0
        {
            return true;
        }
    }
    false
}

/// Flush all registered dirty caches (used by background writeback worker).
pub fn writeback_all() -> usize {
    let strong: Vec<alloc::sync::Arc<dyn CacheParticipant>> = {
        let mut list = PARTICIPANTS.lock();
        list.retain(|w| w.strong_count() > 0);
        list.iter().filter_map(Weak::upgrade).collect()
    };
    let mut flushed = 0usize;
    for p in strong {
        if let Ok(n) = p.writeback_dirty() {
            flushed += n;
        }
    }
    flushed
}

/// Spawn the periodic background writeback kernel worker.
/// Wakes every 250 ms to check dirty watermarks (flushing immediately above 20%
/// dirty RAM) and performs a full periodic flush every 2 s.
#[cfg(not(host_model))]
pub fn start_writeback_worker() {
    fn writeback_loop() -> ! {
        let mut ticks = 0u32;
        loop {
            crate::scheduler::sleep_ms(250);
            ticks = ticks.wrapping_add(1);
            let dirty = DIRTY_PAGES.load(Ordering::Relaxed);
            if dirty >= dirty_bg_limit() || (dirty > 0 && ticks % 8 == 0) {
                let _ = writeback_all();
            }
        }
    }
    crate::scheduler::spawn_kernel_task(writeback_loop, "fs-writeback");
}
