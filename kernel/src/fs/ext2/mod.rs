//! EXT2 filesystem driver (4 KiB blocks, write-back page & block cache,
//! per-group bitmap allocation hints, LBA-sorted writeback coalescing).

pub mod alloc;
pub mod format;
pub mod inode;

use self::alloc::Allocator;
use self::format::{
    EXT2_BLOCK_SIZE, EXT2_ERROR_FS, EXT2_ROOT_INO, EXT2_VALID_FS, GroupDesc, RO_COMPAT_LARGE_FILE,
    RawInode, Superblock, read_u32, write_u16, write_u32,
};
pub use self::inode::Ext2Inode;
use crate::fs::block::BlockDevice;
use crate::fs::cache::{
    BlockCache, CacheParticipant, CachedPage, PageCache, WRITEBACK_BATCHES,
    recommended_block_cache_entries, recommended_page_cache_entries, register_participant,
};
use crate::fs::errno::{Errno, FsResult};
use crate::fs::inode::{FileSystem, FsStat, Inode, NAME_MAX, new_fs_id};
use crate::fs::lock::{Mutex, SleepMutex};
use ::alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use ::alloc::sync::{Arc, Weak};
use ::alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

const MAX_ICACHE_STRONG: usize = 512;
const MAX_WRITEBACK_RUN: usize = 64; // 256 KiB per write_blocks_vec

struct InodeCache {
    by_ino: BTreeMap<u32, Weak<Ext2Inode>>,
    /// Bounded strong-reference ring keeping hot inodes resident across open/close.
    hot: VecDeque<Arc<Ext2Inode>>,
}

impl InodeCache {
    const fn new() -> Self {
        Self {
            by_ino: BTreeMap::new(),
            hot: VecDeque::new(),
        }
    }

    fn get(&self, ino: u32) -> Option<Arc<Ext2Inode>> {
        self.by_ino.get(&ino)?.upgrade()
    }

    fn insert(&mut self, inode: Arc<Ext2Inode>) {
        self.by_ino.insert(inode.ino, Arc::downgrade(&inode));
        self.hot.push_back(inode);
        while self.hot.len() > MAX_ICACHE_STRONG {
            self.hot.pop_front();
        }
    }

    fn remove(&mut self, ino: u32) {
        self.by_ino.remove(&ino);
        self.hot.retain(|e| e.ino != ino);
    }

    fn all_live(&self) -> Vec<Arc<Ext2Inode>> {
        self.by_ino.values().filter_map(Weak::upgrade).collect()
    }
}

pub(super) struct Ext2Inner {
    pub(super) fs_id: u64,
    pub(super) device: Arc<dyn BlockDevice>,
    pub(super) dev_blocks_per_page: u64,
    pub(super) block_cache: BlockCache,
    pub(super) page_cache: PageCache,
    pub(super) allocator: Allocator,
    pub(super) blocks_count: u32,
    pub(super) inodes_count: u32,
    pub(super) inode_size: u16,
    pub(super) has_filetype: bool,
    pub(super) read_only: bool,
    pub(super) large_file_set: AtomicBool,
    pub(super) rename_lock: SleepMutex<()>,
    icache: Mutex<InodeCache>,
    dirty_inodes: Mutex<BTreeSet<u32>>,
    realtime_ns: fn() -> Option<u64>,
}

impl Ext2Inner {
    pub(super) fn now_secs(&self) -> u32 {
        (self.realtime_ns)()
            .map(|ns| (ns / 1_000_000_000) as u32)
            .unwrap_or(0)
    }

    pub(super) fn mark_inode_dirty(&self, ino: u32) {
        self.dirty_inodes.lock().insert(ino);
    }

    pub(super) fn evict_from_icache(&self, ino: u32) {
        self.icache.lock().remove(ino);
        self.dirty_inodes.lock().remove(&ino);
    }

    pub(super) fn note_large_file(&self) -> FsResult<()> {
        if self.large_file_set.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.block_cache.modify_block(0, |blk| {
            let cur = read_u32(blk, 1024 + 100);
            write_u32(blk, 1024 + 100, cur | RO_COMPAT_LARGE_FILE);
        })
    }

    pub(super) fn read_raw_inode(&self, ino: u32) -> FsResult<RawInode> {
        let (blk, off) = self.allocator.inode_location(ino, self.inode_size)?;
        self.block_cache
            .read_block(blk, |data| RawInode::parse(&data[off..off + 128]))
    }

    pub(super) fn write_raw_inode(&self, ino: u32, raw: &RawInode) -> FsResult<()> {
        let (blk, off) = self.allocator.inode_location(ino, self.inode_size)?;
        let size = usize::from(self.inode_size);
        self.block_cache.modify_block(blk, |data| {
            raw.encode(&mut data[off..off + size]);
        })
    }

    pub(super) fn load_inode(self: &Arc<Self>, ino: u32) -> FsResult<Arc<Ext2Inode>> {
        if let Some(cached) = self.icache.lock().get(ino) {
            return Ok(cached);
        }
        let raw = self.read_raw_inode(ino)?;
        let mut icache = self.icache.lock();
        if let Some(existing) = icache.get(ino) {
            return Ok(existing);
        }
        let inode = Arc::new(Ext2Inode::new(ino, self.clone(), raw, false));
        icache.insert(inode.clone());
        Ok(inode)
    }

    pub(super) fn register_new_inode(self: &Arc<Self>, ino: u32, raw: RawInode) -> Arc<Ext2Inode> {
        let inode = Arc::new(Ext2Inode::new(ino, self.clone(), raw, false));
        self.icache.lock().insert(inode.clone());
        inode
    }

    /// Flush dirty `PageCache` pages for a single inode, sorted & coalesced by LBA.
    pub(super) fn flush_inode_pages(self: &Arc<Self>, ino: u32) -> FsResult<usize> {
        let pages = self.page_cache.dirty_pages_for_inode(u64::from(ino));
        self.flush_page_list(pages)
    }

    /// Flush all dirty `PageCache` pages across all inodes, sorted & coalesced by LBA.
    pub(super) fn flush_all_pages(self: &Arc<Self>) -> FsResult<usize> {
        let pages = self.page_cache.all_dirty_pages();
        self.flush_page_list(pages)
    }

    fn flush_page_list(self: &Arc<Self>, pages: Vec<Arc<CachedPage>>) -> FsResult<usize> {
        if pages.is_empty() {
            return Ok(0);
        }
        // Resolve (phys_block, page) pairs.
        let mut resolved: Vec<(u32, Arc<CachedPage>)> = Vec::with_capacity(pages.len());
        let mut last_ino: Option<(u32, Arc<Ext2Inode>)> = None;
        for page in pages {
            let ino = page.ino as u32;
            let inode = match &last_ino {
                Some((cached_ino, node)) if *cached_ino == ino => node.clone(),
                _ => {
                    let node = self.load_inode(ino)?;
                    last_ino = Some((ino, node.clone()));
                    node
                }
            };
            let phys = inode.resolve_block(page.page_idx)?;
            if phys != 0 {
                resolved.push((phys, page));
            }
        }
        if resolved.is_empty() {
            return Ok(0);
        }
        resolved.sort_unstable_by_key(|(phys, _)| *phys);

        let mut flushed = 0usize;
        let mut i = 0usize;
        while i < resolved.len() {
            let start_phys = resolved[i].0;
            let mut end = i + 1;
            while end < resolved.len()
                && end - i < MAX_WRITEBACK_RUN
                && resolved[end].0 == start_phys + (end - i) as u32
            {
                end += 1;
            }
            let batch = &resolved[i..end];
            // Zero-copy writeback: hold read locks directly on the PageCache
            // frames in ascending physical LBA order and pass their slices to
            // `write_blocks_vec`.
            let mut guards = Vec::with_capacity(batch.len());
            let mut seqs = Vec::with_capacity(batch.len());
            for (_, page) in batch {
                let (guard, seq) = page.read_guard_for_writeback()?;
                guards.push(guard);
                seqs.push(seq);
            }
            let slices: Vec<&[u8]> = guards.iter().map(|g| &g[..]).collect();
            let dev_lba = u64::from(start_phys) * self.dev_blocks_per_page;
            self.device.write_blocks_vec(dev_lba, &slices)?;
            WRITEBACK_BATCHES.fetch_add(1, Ordering::Relaxed);
            for ((_, page), seq) in batch.iter().zip(seqs.iter().copied()) {
                page.clear_dirty_if_unchanged(seq);
            }
            drop(guards);
            flushed += batch.len();
            i = end;
        }
        Ok(flushed)
    }

    /// Flush all dirty in-memory inodes to their inode table blocks in `BlockCache`.
    pub(super) fn flush_dirty_inodes(self: &Arc<Self>) -> FsResult<()> {
        let dirty: Vec<u32> = {
            let mut set = self.dirty_inodes.lock();
            let v: Vec<u32> = set.iter().copied().collect();
            set.clear();
            v
        };
        for ino in dirty {
            let node = self.icache.lock().get(ino);
            if let Some(node) = node {
                node.flush_meta()?;
            }
        }
        // Also flush any live inodes still marked dirty.
        let live = self.icache.lock().all_live();
        for node in live {
            node.flush_meta()?;
        }
        Ok(())
    }

    fn set_superblock_state(&self, state: u16) -> FsResult<()> {
        let now = self.now_secs();
        self.block_cache.modify_block(0, |blk| {
            write_u32(blk, 1024 + 48, now); // s_wtime
            write_u16(blk, 1024 + 58, state); // s_state
        })
    }
}

impl CacheParticipant for Ext2Inner {
    fn reclaim_clean(&self, target: usize) -> usize {
        let from_pages = self.page_cache.reclaim_clean(target);
        if from_pages >= target {
            return from_pages;
        }
        from_pages + self.block_cache.reclaim_clean(target - from_pages)
    }

    fn writeback_dirty(&self) -> FsResult<usize> {
        if self.read_only {
            return Ok(0);
        }
        // Only flush block cache metadata from background worker (page cache
        // writeback needs `Arc<Ext2Inner>`, handled via `Ext2Fs::writeback_dirty`).
        self.block_cache.flush_all()
    }
}

/// Mounted EXT2 filesystem.
pub struct Ext2Fs {
    inner: Arc<Ext2Inner>,
    root: Arc<Ext2Inode>,
}

impl Ext2Fs {
    /// Mount an EXT2 filesystem backed by `device`.
    pub fn mount(device: Arc<dyn BlockDevice>, read_only: bool) -> FsResult<Arc<Self>> {
        #[cfg(not(host_model))]
        let realtime_ns = crate::time::realtime_ns;
        #[cfg(host_model)]
        let realtime_ns = || None;
        Self::mount_with_clock(device, read_only, realtime_ns)
    }

    pub fn mount_with_clock(
        device: Arc<dyn BlockDevice>,
        read_only: bool,
        realtime_ns: fn() -> Option<u64>,
    ) -> FsResult<Arc<Self>> {
        let bs = device.block_size();
        if bs > EXT2_BLOCK_SIZE || !EXT2_BLOCK_SIZE.is_multiple_of(bs) {
            return Err(Errno::EINVAL);
        }
        let dev_blocks_per_page = (EXT2_BLOCK_SIZE / bs) as u64;
        // Budget cache sizes dynamically from usable RAM (reclaimable under pressure).
        let block_cache = BlockCache::new(device.clone(), recommended_block_cache_entries())?;
        let page_cache = PageCache::new(recommended_page_cache_entries());

        let sb = block_cache.read_block(0, |blk| Superblock::parse(&blk[1024..2048]))??;
        let read_only = read_only || device.is_read_only() || sb.requires_read_only();

        let mut descs = Vec::with_capacity(sb.group_count as usize);
        for g in 0..sb.group_count as usize {
            let byte_off = g * GroupDesc::SIZE;
            let bgdt_block = 1 + (byte_off / EXT2_BLOCK_SIZE) as u64;
            let off = byte_off % EXT2_BLOCK_SIZE;
            let desc = block_cache.read_block(bgdt_block, |blk| {
                GroupDesc::parse(&blk[off..off + GroupDesc::SIZE])
            })?;
            descs.push(desc);
        }

        let allocator = Allocator::new(&sb, descs);
        let large_file_set = AtomicBool::new(sb.feature_ro_compat & RO_COMPAT_LARGE_FILE != 0);
        let inner = Arc::new(Ext2Inner {
            fs_id: new_fs_id(),
            device,
            dev_blocks_per_page,
            block_cache,
            page_cache,
            allocator,
            blocks_count: sb.blocks_count,
            inodes_count: sb.inodes_count,
            inode_size: sb.inode_size,
            has_filetype: sb.has_filetype(),
            read_only,
            large_file_set,
            rename_lock: SleepMutex::new(()),
            icache: Mutex::new(InodeCache::new()),
            dirty_inodes: Mutex::new(BTreeSet::new()),
            realtime_ns,
        });

        if !read_only {
            inner.set_superblock_state(EXT2_ERROR_FS)?;
            inner.block_cache.flush_all()?;
        }

        let root = inner.load_inode(EXT2_ROOT_INO)?;
        if root.stat().kind != crate::fs::InodeKind::Directory {
            return Err(Errno::EINVAL);
        }

        let fs = Arc::new(Self { inner, root });
        register_participant(Arc::downgrade(&fs) as Weak<dyn CacheParticipant>);
        Ok(fs)
    }

    pub fn free_blocks(&self) -> u32 {
        self.inner.allocator.free_blocks()
    }

    pub fn free_inodes(&self) -> u32 {
        self.inner.allocator.free_inodes()
    }
}

impl CacheParticipant for Ext2Fs {
    fn reclaim_clean(&self, target: usize) -> usize {
        self.inner.reclaim_clean(target)
    }

    fn writeback_dirty(&self) -> FsResult<usize> {
        if self.inner.read_only {
            return Ok(0);
        }
        let data_flushed = self.inner.flush_all_pages()?;
        self.inner.flush_dirty_inodes()?;
        self.inner
            .allocator
            .sync_superblock_counts(&self.inner.block_cache)?;
        let meta_flushed = self.inner.block_cache.flush_all()?;
        Ok(data_flushed + meta_flushed)
    }
}

impl FileSystem for Ext2Fs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn name(&self) -> &'static str {
        "ext2"
    }

    fn is_read_only(&self) -> bool {
        self.inner.read_only
    }

    fn statfs(&self) -> FsStat {
        let free_blocks = u64::from(self.inner.allocator.free_blocks());
        let free_inodes = u64::from(self.inner.allocator.free_inodes());
        FsStat {
            fs_type: u64::from(format::EXT2_MAGIC),
            bsize: EXT2_BLOCK_SIZE as u64,
            blocks: u64::from(self.inner.blocks_count),
            bfree: free_blocks,
            bavail: free_blocks,
            files: u64::from(self.inner.inodes_count),
            ffree: free_inodes,
            namelen: NAME_MAX as u64,
        }
    }

    fn sync(&self) -> FsResult<()> {
        if self.inner.read_only {
            return Ok(());
        }
        self.inner.flush_all_pages()?;
        self.inner.flush_dirty_inodes()?;
        self.inner
            .allocator
            .sync_superblock_counts(&self.inner.block_cache)?;
        self.inner.block_cache.flush_all()?;
        self.inner.device.flush()
    }

    fn unmount(&self) -> FsResult<()> {
        if self.inner.read_only {
            return Ok(());
        }
        self.inner.flush_all_pages()?;
        self.inner.flush_dirty_inodes()?;
        // Drop strong hot icache references so any unlinked inodes finalize.
        self.inner.icache.lock().hot.clear();
        self.inner
            .allocator
            .sync_superblock_counts(&self.inner.block_cache)?;
        self.inner.set_superblock_state(EXT2_VALID_FS)?;
        self.inner.block_cache.flush_all()?;
        self.inner.device.flush()
    }
}
