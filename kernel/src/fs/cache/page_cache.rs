//! Sharded 4 KiB write-back file page cache keyed by `(ino, page_idx)`.
//!
//! Feeds `read_at`/`write_at`, demand-paged `execve`, `MAP_PRIVATE` CoW, and
//! `MAP_SHARED` dirty-tracked mappings from the exact same `PhysFrame`s with
//! zero double-buffering.

use super::frame_pool::{CACHE_PAGE_SIZE, CacheFrame};
use super::{CACHE_HITS, CACHE_MISSES, CACHED_PAGES, DIRTY_PAGES, RECLAIMED_PAGES};
use crate::fs::errno::{Errno, FsResult};
use crate::fs::lock::{Mutex, SleepRwLock, SleepRwLockReadGuard};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Deref;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const SHARDS: usize = 128;

struct PageData {
    frame: CacheFrame,
    valid: bool,
}

/// Borrowed read-locked view of a cached 4 KiB page for zero-copy DMA writeback.
pub struct PageReadGuard<'a> {
    guard: SleepRwLockReadGuard<'a, PageData>,
}

impl Deref for PageReadGuard<'_> {
    type Target = [u8; CACHE_PAGE_SIZE];

    fn deref(&self) -> &Self::Target {
        self.guard.frame.as_bytes()
    }
}

pub struct CachedPage {
    pub ino: u64,
    pub page_idx: u64,
    data: SleepRwLock<PageData>,
    referenced: AtomicBool,
    dirty: AtomicBool,
    write_seq: AtomicU64,
}

impl CachedPage {
    fn new(ino: u64, page_idx: u64, frame: CacheFrame, valid: bool) -> Self {
        Self {
            ino,
            page_idx,
            data: SleepRwLock::new(PageData { frame, valid }),
            referenced: AtomicBool::new(true),
            dirty: AtomicBool::new(false),
            write_seq: AtomicU64::new(0),
        }
    }

    pub fn mark_dirty(&self) {
        self.write_seq.fetch_add(1, Ordering::AcqRel);
        if !self.dirty.swap(true, Ordering::AcqRel) {
            DIRTY_PAGES.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    pub fn write_seq(&self) -> u64 {
        self.write_seq.load(Ordering::Acquire)
    }

    pub fn clear_dirty_if_unchanged(&self, seq: u64) {
        if self.write_seq.load(Ordering::Acquire) == seq && self.dirty.swap(false, Ordering::AcqRel)
        {
            DIRTY_PAGES.fetch_sub(1, Ordering::Relaxed);
        }
    }

    pub fn with_read<R>(&self, f: impl FnOnce(&[u8; CACHE_PAGE_SIZE]) -> R) -> FsResult<R> {
        let guard = self.data.read();
        if !guard.valid {
            return Err(Errno::EIO);
        }
        Ok(f(guard.frame.as_bytes()))
    }

    pub fn with_write<R>(&self, f: impl FnOnce(&mut [u8; CACHE_PAGE_SIZE]) -> R) -> FsResult<R> {
        let mut guard = self.data.write();
        if !guard.valid {
            return Err(Errno::EIO);
        }
        let result = f(guard.frame.as_bytes_mut());
        self.mark_dirty();
        Ok(result)
    }

    /// Acquire a read-locked zero-copy view of this page for DMA writeback,
    /// returning `(guard, write_seq)` observed under the read lock.
    pub fn read_guard_for_writeback(&self) -> FsResult<(PageReadGuard<'_>, u64)> {
        let guard = self.data.read();
        if !guard.valid {
            return Err(Errno::EIO);
        }
        let seq = self.write_seq.load(Ordering::Acquire);
        Ok((PageReadGuard { guard }, seq))
    }

    #[cfg(not(host_model))]
    pub fn retain_phys_frame(&self) -> Option<crate::mm::PhysFrame> {
        let guard = self.data.read();
        if !guard.valid {
            return None;
        }
        self.referenced.store(true, Ordering::Relaxed);
        guard.frame.retain_phys_frame()
    }
}

struct Shard {
    entries: Vec<Arc<CachedPage>>,
    clock_hand: usize,
}

impl Shard {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            clock_hand: 0,
        }
    }

    fn find(&self, ino: u64, page_idx: u64) -> Option<Arc<CachedPage>> {
        self.entries
            .iter()
            .find(|e| e.ino == ino && e.page_idx == page_idx)
            .cloned()
    }

    fn remove(&mut self, ino: u64, page_idx: u64) -> Option<Arc<CachedPage>> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.ino == ino && e.page_idx == page_idx)?;
        let removed = self.entries.swap_remove(pos);
        if self.clock_hand >= self.entries.len() {
            self.clock_hand = 0;
        }
        Some(removed)
    }
}

pub struct PageCache {
    max_entries: usize,
    resident: AtomicUsize,
    reclaim_shard: AtomicUsize,
    shards: [Mutex<Shard>; SHARDS],
}

impl PageCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(SHARDS),
            resident: AtomicUsize::new(0),
            reclaim_shard: AtomicUsize::new(0),
            shards: [const { Mutex::new(Shard::new()) }; SHARDS],
        }
    }

    pub fn resident_count(&self) -> usize {
        self.resident.load(Ordering::Relaxed)
    }

    pub fn contains(&self, ino: u64, page_idx: u64) -> bool {
        let si = Self::shard_index(ino, page_idx);
        self.shards[si].lock().find(ino, page_idx).is_some()
    }

    /// Insert a pre-loaded clean frame (from sequential read-ahead) if `(ino, page_idx)`
    /// is not already cached.
    pub fn insert_preloaded(&self, ino: u64, page_idx: u64, frame: CacheFrame) {
        self.maybe_evict_one();
        let si = Self::shard_index(ino, page_idx);
        let mut shard = self.shards[si].lock();
        if shard.find(ino, page_idx).is_some() {
            return;
        }
        let entry = Arc::new(CachedPage::new(ino, page_idx, frame, true));
        entry.referenced.store(false, Ordering::Relaxed);
        shard.entries.push(entry);
        self.resident.fetch_add(1, Ordering::Relaxed);
        CACHED_PAGES.fetch_add(1, Ordering::Relaxed);
    }

    fn shard_index(ino: u64, page_idx: u64) -> usize {
        let h = ino
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .wrapping_add(page_idx.wrapping_mul(0xbf58_476d_1ce4_e5b9));
        ((h >> 32) as usize) & (SHARDS - 1)
    }

    fn maybe_evict_one(&self) {
        if self.resident.load(Ordering::Relaxed) >= self.max_entries {
            if self.reclaim_clean(8) == 0 {
                let _ = super::writeback_all();
                self.reclaim_clean(16);
            }
        }
    }

    /// Fetch `(ino, page_idx)` from cache, or allocate a frame and populate it
    /// via `loader` (unless `skip_load` is true, in which case the frame starts
    /// zeroed—used when overwriting a whole page or extending past EOF).
    pub fn get_or_load(
        &self,
        ino: u64,
        page_idx: u64,
        skip_load: bool,
        loader: impl FnOnce(&mut [u8; CACHE_PAGE_SIZE]) -> FsResult<()>,
    ) -> FsResult<Arc<CachedPage>> {
        let si = Self::shard_index(ino, page_idx);
        {
            let shard = self.shards[si].lock();
            if let Some(entry) = shard.find(ino, page_idx) {
                entry.referenced.store(true, Ordering::Relaxed);
                CACHE_HITS.fetch_add(1, Ordering::Relaxed);
                return Ok(entry);
            }
        }

        self.maybe_evict_one();
        CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
        let frame = CacheFrame::alloc_zeroed()?;

        let mut shard = self.shards[si].lock();
        if let Some(existing) = shard.find(ino, page_idx) {
            drop(shard);
            drop(frame);
            existing.referenced.store(true, Ordering::Relaxed);
            return Ok(existing);
        }
        let entry = Arc::new(CachedPage::new(ino, page_idx, frame, skip_load));
        let mut write_guard = entry
            .data
            .try_write()
            .expect("fresh CachedPage is uncontended");
        shard.entries.push(entry.clone());
        self.resident.fetch_add(1, Ordering::Relaxed);
        CACHED_PAGES.fetch_add(1, Ordering::Relaxed);
        drop(shard);

        if !skip_load {
            if let Err(err) = loader(write_guard.frame.as_bytes_mut()) {
                drop(write_guard);
                let mut shard = self.shards[si].lock();
                if shard.remove(ino, page_idx).is_some() {
                    self.resident.fetch_sub(1, Ordering::Relaxed);
                    CACHED_PAGES.fetch_sub(1, Ordering::Relaxed);
                }
                return Err(err);
            }
            write_guard.valid = true;
        }
        drop(write_guard);
        Ok(entry)
    }

    /// Collect all dirty pages belonging to `ino`, sorted by `page_idx`.
    pub fn dirty_pages_for_inode(&self, ino: u64) -> Vec<Arc<CachedPage>> {
        let mut out = Vec::new();
        for shard in &self.shards {
            let guard = shard.lock();
            for entry in &guard.entries {
                if entry.ino == ino && entry.is_dirty() {
                    out.push(entry.clone());
                }
            }
        }
        out.sort_unstable_by_key(|p| p.page_idx);
        out
    }

    /// Collect all dirty pages across every inode, sorted by `(ino, page_idx)`.
    pub fn all_dirty_pages(&self) -> Vec<Arc<CachedPage>> {
        let mut out = Vec::new();
        for shard in &self.shards {
            let guard = shard.lock();
            for entry in &guard.entries {
                if entry.is_dirty() {
                    out.push(entry.clone());
                }
            }
        }
        out.sort_unstable_by_key(|p| (p.ino, p.page_idx));
        out
    }

    /// Drop pages at or beyond `new_size`, and zero the tail of any partial last page.
    pub fn truncate(&self, ino: u64, new_size: u64) {
        let keep_pages = new_size.div_ceil(CACHE_PAGE_SIZE as u64);
        let tail_offset = (new_size % CACHE_PAGE_SIZE as u64) as usize;
        let mut removed_total = 0usize;
        let mut removed_dirty = 0usize;

        for shard in &self.shards {
            let mut guard = shard.lock();
            let mut i = 0;
            while i < guard.entries.len() {
                if guard.entries[i].ino == ino && guard.entries[i].page_idx >= keep_pages {
                    let evicted = guard.entries.swap_remove(i);
                    removed_total += 1;
                    if evicted.dirty.swap(false, Ordering::AcqRel) {
                        removed_dirty += 1;
                    }
                    if guard.clock_hand >= guard.entries.len() {
                        guard.clock_hand = 0;
                    }
                } else {
                    i += 1;
                }
            }
        }
        if removed_total != 0 {
            self.resident.fetch_sub(removed_total, Ordering::Relaxed);
            CACHED_PAGES.fetch_sub(removed_total, Ordering::Relaxed);
        }
        if removed_dirty != 0 {
            DIRTY_PAGES.fetch_sub(removed_dirty, Ordering::Relaxed);
        }

        if tail_offset != 0 {
            let last_page_idx = new_size / CACHE_PAGE_SIZE as u64;
            let si = Self::shard_index(ino, last_page_idx);
            let maybe = self.shards[si].lock().find(ino, last_page_idx);
            if let Some(page) = maybe {
                let mut guard = page.data.write();
                if guard.valid {
                    guard.frame.as_bytes_mut()[tail_offset..].fill(0);
                    page.mark_dirty();
                }
            }
        }
    }

    /// Discard all cached pages for `ino` (called when an unlinked inode is freed).
    pub fn invalidate_inode(&self, ino: u64) {
        self.truncate(ino, 0);
    }

    /// Reclaim up to `target` clean, unmapped pages via CLOCK.
    pub fn reclaim_clean(&self, target: usize) -> usize {
        let mut reclaimed = 0usize;
        let start = self.reclaim_shard.fetch_add(1, Ordering::Relaxed) & (SHARDS - 1);
        for pass in 0..2 {
            for step in 0..SHARDS {
                if reclaimed >= target {
                    return reclaimed;
                }
                let si = (start + step) & (SHARDS - 1);
                let Some(mut shard) = self.shards[si].try_lock() else {
                    continue;
                };
                let len = shard.entries.len();
                let mut scanned = 0;
                while scanned < len && reclaimed < target && !shard.entries.is_empty() {
                    let idx = shard.clock_hand % shard.entries.len();
                    let evictable = {
                        let entry = &shard.entries[idx];
                        if entry.is_dirty() || Arc::strong_count(entry) != 1 {
                            false
                        } else if entry.referenced.swap(false, Ordering::AcqRel) && pass == 0 {
                            false
                        } else if let Some(g) = entry.data.try_read() {
                            g.frame.is_exclusively_owned()
                        } else {
                            false
                        }
                    };
                    if evictable {
                        let evicted = shard.entries.swap_remove(idx);
                        if shard.clock_hand >= shard.entries.len() {
                            shard.clock_hand = 0;
                        }
                        self.resident.fetch_sub(1, Ordering::Relaxed);
                        CACHED_PAGES.fetch_sub(1, Ordering::Relaxed);
                        RECLAIMED_PAGES.fetch_add(1, Ordering::Relaxed);
                        drop(evicted);
                        reclaimed += 1;
                    } else {
                        shard.clock_hand = (idx + 1) % shard.entries.len();
                    }
                    scanned += 1;
                }
            }
        }
        reclaimed
    }
}

impl Drop for PageCache {
    fn drop(&mut self) {
        let mut total = 0usize;
        let mut dirty = 0usize;
        for shard in &self.shards {
            let mut guard = shard.lock();
            for entry in guard.entries.drain(..) {
                total += 1;
                if entry.dirty.swap(false, Ordering::AcqRel) {
                    dirty += 1;
                }
            }
        }
        if total != 0 {
            CACHED_PAGES.fetch_sub(total, Ordering::Relaxed);
        }
        if dirty != 0 {
            DIRTY_PAGES.fetch_sub(dirty, Ordering::Relaxed);
        }
    }
}
