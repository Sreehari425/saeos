//! Sharded 4 KiB write-back metadata block cache with LBA-sorted coalesced
//! writeback and CLOCK eviction.

use super::frame_pool::{CACHE_PAGE_SIZE, CacheFrame};
use super::{
    CACHE_HITS, CACHE_MISSES, CACHED_PAGES, DIRTY_PAGES, RECLAIMED_PAGES, WRITEBACK_BATCHES,
};
use crate::fs::block::BlockDevice;
use crate::fs::errno::{Errno, FsResult};
use crate::fs::lock::{Mutex, SleepRwLock};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const SHARDS: usize = 64;
const MAX_COALESCE_BLOCKS: usize = 64; // 256 KiB per write_blocks_vec

struct BlockData {
    frame: CacheFrame,
    valid: bool,
}

pub struct CachedBlock {
    pub block_idx: u64,
    data: SleepRwLock<BlockData>,
    referenced: AtomicBool,
    dirty: AtomicBool,
    write_seq: AtomicU64,
}

impl CachedBlock {
    fn new(block_idx: u64, frame: CacheFrame, valid: bool) -> Self {
        Self {
            block_idx,
            data: SleepRwLock::new(BlockData { frame, valid }),
            referenced: AtomicBool::new(true),
            dirty: AtomicBool::new(false),
            write_seq: AtomicU64::new(0),
        }
    }

    fn mark_dirty(&self) {
        self.write_seq.fetch_add(1, Ordering::AcqRel);
        if !self.dirty.swap(true, Ordering::AcqRel) {
            DIRTY_PAGES.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn clear_dirty_if_unchanged(&self, seq: u64) {
        if self.write_seq.load(Ordering::Acquire) == seq && self.dirty.swap(false, Ordering::AcqRel)
        {
            DIRTY_PAGES.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

struct Shard {
    entries: Vec<Arc<CachedBlock>>,
    clock_hand: usize,
}

impl Shard {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            clock_hand: 0,
        }
    }

    fn find(&self, block_idx: u64) -> Option<Arc<CachedBlock>> {
        self.entries
            .iter()
            .find(|e| e.block_idx == block_idx)
            .cloned()
    }

    fn remove(&mut self, block_idx: u64) -> Option<Arc<CachedBlock>> {
        let pos = self.entries.iter().position(|e| e.block_idx == block_idx)?;
        let removed = self.entries.swap_remove(pos);
        if self.clock_hand >= self.entries.len() {
            self.clock_hand = 0;
        }
        Some(removed)
    }
}

/// Write-back block cache operating in fixed 4 KiB blocks over a [`BlockDevice`].
pub struct BlockCache {
    device: Arc<dyn BlockDevice>,
    /// Number of underlying device blocks per 4 KiB cache block (e.g. 8 for 512 B sectors).
    dev_blocks_per_page: u64,
    max_entries: usize,
    resident: AtomicUsize,
    reclaim_shard: AtomicUsize,
    shards: [Mutex<Shard>; SHARDS],
}

impl BlockCache {
    pub fn new(device: Arc<dyn BlockDevice>, max_entries: usize) -> FsResult<Self> {
        let bs = device.block_size();
        if bs > CACHE_PAGE_SIZE || !CACHE_PAGE_SIZE.is_multiple_of(bs) {
            return Err(Errno::EINVAL);
        }
        Ok(Self {
            device,
            dev_blocks_per_page: (CACHE_PAGE_SIZE / bs) as u64,
            max_entries: max_entries.max(SHARDS),
            resident: AtomicUsize::new(0),
            reclaim_shard: AtomicUsize::new(0),
            shards: [const { Mutex::new(Shard::new()) }; SHARDS],
        })
    }

    pub fn device(&self) -> &Arc<dyn BlockDevice> {
        &self.device
    }

    pub fn resident_count(&self) -> usize {
        self.resident.load(Ordering::Relaxed)
    }

    fn shard_index(block_idx: u64) -> usize {
        let h = block_idx.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        ((h >> 32) as usize) & (SHARDS - 1)
    }

    fn dev_lba(&self, block_idx: u64) -> FsResult<u64> {
        block_idx
            .checked_mul(self.dev_blocks_per_page)
            .ok_or(Errno::EIO)
    }

    fn maybe_evict_one(&self) {
        if self.resident.load(Ordering::Relaxed) >= self.max_entries {
            if self.reclaim_clean(8) == 0 {
                let _ = self.flush_all();
                self.reclaim_clean(16);
            }
        }
    }

    /// Look up or load block `block_idx` (4 KiB) from disk, returning a cached entry.
    fn get_or_load(&self, block_idx: u64, zero_init: bool) -> FsResult<Arc<CachedBlock>> {
        let si = Self::shard_index(block_idx);
        {
            let shard = self.shards[si].lock();
            if let Some(entry) = shard.find(block_idx) {
                entry.referenced.store(true, Ordering::Relaxed);
                CACHE_HITS.fetch_add(1, Ordering::Relaxed);
                return Ok(entry);
            }
        }

        self.maybe_evict_one();
        CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
        let frame = CacheFrame::alloc_zeroed()?;

        // Insert under shard lock, acquiring write lock BEFORE releasing shard lock
        // so concurrent callers wait on the write lock until the disk read completes.
        let mut shard = self.shards[si].lock();
        if let Some(existing) = shard.find(block_idx) {
            drop(shard);
            drop(frame);
            existing.referenced.store(true, Ordering::Relaxed);
            return Ok(existing);
        }
        let entry = Arc::new(CachedBlock::new(block_idx, frame, zero_init));
        let mut write_guard = entry
            .data
            .try_write()
            .expect("fresh CachedBlock is uncontended");
        shard.entries.push(entry.clone());
        self.resident.fetch_add(1, Ordering::Relaxed);
        CACHED_PAGES.fetch_add(1, Ordering::Relaxed);
        drop(shard);

        if zero_init {
            entry.mark_dirty();
            drop(write_guard);
            return Ok(entry);
        }

        let lba = self.dev_lba(block_idx)?;
        if let Err(err) = self
            .device
            .read_blocks(lba, write_guard.frame.as_bytes_mut())
        {
            drop(write_guard);
            let mut shard = self.shards[si].lock();
            if shard.remove(block_idx).is_some() {
                self.resident.fetch_sub(1, Ordering::Relaxed);
                CACHED_PAGES.fetch_sub(1, Ordering::Relaxed);
            }
            return Err(err);
        }
        write_guard.valid = true;
        drop(write_guard);
        Ok(entry)
    }

    /// Read a 4 KiB block through the cache.
    pub fn read_block<R>(
        &self,
        block_idx: u64,
        f: impl FnOnce(&[u8; CACHE_PAGE_SIZE]) -> R,
    ) -> FsResult<R> {
        let entry = self.get_or_load(block_idx, false)?;
        let guard = entry.data.read();
        if !guard.valid {
            return Err(Errno::EIO);
        }
        Ok(f(guard.frame.as_bytes()))
    }

    /// Modify a 4 KiB block in place and mark it dirty.
    pub fn modify_block<R>(
        &self,
        block_idx: u64,
        f: impl FnOnce(&mut [u8; CACHE_PAGE_SIZE]) -> R,
    ) -> FsResult<R> {
        let entry = self.get_or_load(block_idx, false)?;
        let mut guard = entry.data.write();
        if !guard.valid {
            return Err(Errno::EIO);
        }
        let result = f(guard.frame.as_bytes_mut());
        entry.mark_dirty();
        Ok(result)
    }

    /// Overwrite a 4 KiB block starting from zeroes (skips disk read on miss)
    /// and mark it dirty.
    pub fn write_zeroed_block<R>(
        &self,
        block_idx: u64,
        f: impl FnOnce(&mut [u8; CACHE_PAGE_SIZE]) -> R,
    ) -> FsResult<R> {
        let entry = self.get_or_load(block_idx, true)?;
        let mut guard = entry.data.write();
        guard.frame.as_bytes_mut().fill(0);
        guard.valid = true;
        let result = f(guard.frame.as_bytes_mut());
        entry.mark_dirty();
        Ok(result)
    }

    /// Flush all dirty blocks sorted by ascending LBA, coalescing contiguous
    /// runs into multi-block scatter-gather writes.
    pub fn flush_all(&self) -> FsResult<usize> {
        let mut dirty: Vec<Arc<CachedBlock>> = Vec::new();
        for shard in &self.shards {
            let guard = shard.lock();
            for entry in &guard.entries {
                if entry.dirty.load(Ordering::Acquire) {
                    dirty.push(entry.clone());
                }
            }
        }
        if dirty.is_empty() {
            return Ok(0);
        }
        dirty.sort_unstable_by_key(|e| e.block_idx);
        let mut flushed = 0usize;
        let mut i = 0usize;
        while i < dirty.len() {
            let start_block = dirty[i].block_idx;
            let mut end = i + 1;
            while end < dirty.len()
                && end - i < MAX_COALESCE_BLOCKS
                && dirty[end].block_idx == start_block + (end - i) as u64
            {
                end += 1;
            }
            let batch = &dirty[i..end];
            // Acquire read locks in ascending block_idx order (deadlock-free).
            let mut guards = Vec::with_capacity(batch.len());
            let mut seqs = Vec::with_capacity(batch.len());
            for entry in batch {
                let g = entry.data.read();
                let seq = entry.write_seq.load(Ordering::Acquire);
                guards.push(g);
                seqs.push(seq);
            }
            let slices: Vec<&[u8]> = guards.iter().map(|g| &g.frame.as_bytes()[..]).collect();
            let lba = self.dev_lba(start_block)?;
            self.device.write_blocks_vec(lba, &slices)?;
            WRITEBACK_BATCHES.fetch_add(1, Ordering::Relaxed);
            for (entry, seq) in batch.iter().zip(seqs.into_iter()) {
                entry.clear_dirty_if_unchanged(seq);
            }
            drop(guards);
            flushed += batch.len();
            i = end;
        }
        Ok(flushed)
    }

    /// Reclaim up to `target` clean, unpinned blocks using CLOCK across shards.
    /// Uses `try_lock()` so it is safe to call from frame-allocator reclaim.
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
                        if entry.dirty.load(Ordering::Acquire) || Arc::strong_count(entry) != 1 {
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

impl Drop for BlockCache {
    fn drop(&mut self) {
        let mut clean_drop = 0usize;
        let mut dirty_drop = 0usize;
        for shard in &self.shards {
            let mut guard = shard.lock();
            for entry in guard.entries.drain(..) {
                clean_drop += 1;
                if entry.dirty.swap(false, Ordering::AcqRel) {
                    dirty_drop += 1;
                }
            }
        }
        if clean_drop != 0 {
            CACHED_PAGES.fetch_sub(clean_drop, Ordering::Relaxed);
        }
        if dirty_drop != 0 {
            DIRTY_PAGES.fetch_sub(dirty_drop, Ordering::Relaxed);
        }
    }
}
