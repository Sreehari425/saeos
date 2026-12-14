//! EXT2 inode implementation: direct/indirect block mapping, extent-run cache,
//! `PageCache`-backed file I/O, directory operations, symlinks, hardlinks, and
//! atomic rename.

use super::Ext2Inner;
use super::format::{
    DIRECT_BLOCKS, DOUBLE_LIMIT, EXT2_BLOCK_SIZE, EXT2_ROOT_INO, PTRS_PER_BLOCK, RawInode, S_IFMT,
    SINGLE_LIMIT, TRIPLE_LIMIT, dir_rec_len, ft_to_kind, kind_to_ft, kind_to_mode, read_u16,
    read_u32, write_u16, write_u32,
};
use crate::fs::cache::{CACHE_PAGE_SIZE, CacheFrame, CachedPage};
use crate::fs::credentials::Permissions;
use crate::fs::errno::{Errno, FsResult};
use crate::fs::inode::{DirEntry, Inode, InodeKind, Stat, check_name};
use crate::fs::lock::SleepMutex;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;

const SECTORS_PER_BLOCK: u32 = (EXT2_BLOCK_SIZE / 512) as u32; // 8

pub(super) struct InodeMeta {
    pub raw: RawInode,
    pub dirty: bool,
    /// Last resolved contiguous run `(logical_start, phys_start, run_len)`.
    pub extent_hint: Option<(u64, u32, u32)>,
    /// Last allocated physical block (goal hint for contiguous growth).
    pub alloc_goal: Option<u32>,
    /// Lazy in-memory hash/tree index for multi-block directories (> 1 block).
    pub dir_index: Option<BTreeMap<String, u32>>,
}

pub struct Ext2Inode {
    pub(super) ino: u32,
    pub(super) fs: Arc<Ext2Inner>,
    pub(super) meta: SleepMutex<InodeMeta>,
}

impl Ext2Inode {
    pub(super) fn new(ino: u32, fs: Arc<Ext2Inner>, raw: RawInode, dirty: bool) -> Self {
        let alloc_goal = raw.block.iter().rev().copied().find(|&b| b != 0);
        Self {
            ino,
            fs,
            meta: SleepMutex::new(InodeMeta {
                raw,
                dirty,
                extent_hint: None,
                alloc_goal,
                dir_index: None,
            }),
        }
    }

    pub fn ino(&self) -> u32 {
        self.ino
    }

    /// Persist this inode's metadata to its inode-table block in `BlockCache`
    /// if dirty.
    pub(super) fn flush_meta(&self) -> FsResult<()> {
        let mut meta = self.meta.lock();
        if !meta.dirty {
            return Ok(());
        }
        self.fs.write_raw_inode(self.ino, &meta.raw)?;
        meta.dirty = false;
        Ok(())
    }

    /// Resolve logical 4 KiB block `logical` to its physical block number
    /// (`0` = sparse hole / unallocated).
    pub(super) fn resolve_block(&self, logical: u64) -> FsResult<u32> {
        let mut meta = self.meta.lock();
        self.resolve_block_locked(&mut meta, logical)
    }

    fn resolve_block_locked(&self, meta: &mut InodeMeta, logical: u64) -> FsResult<u32> {
        if let Some((l_start, p_start, len)) = meta.extent_hint
            && logical >= l_start
            && logical < l_start + u64::from(len)
        {
            return Ok(p_start + (logical - l_start) as u32);
        }

        let phys = if logical < DIRECT_BLOCKS {
            meta.raw.block[logical as usize]
        } else if logical < SINGLE_LIMIT {
            let ind = meta.raw.block[12];
            if ind == 0 {
                0
            } else {
                self.read_ptr(ind, (logical - DIRECT_BLOCKS) as usize)?
            }
        } else if logical < DOUBLE_LIMIT {
            let dind = meta.raw.block[13];
            if dind == 0 {
                0
            } else {
                let rel = logical - SINGLE_LIMIT;
                let l1 = self.read_ptr(dind, (rel / PTRS_PER_BLOCK) as usize)?;
                if l1 == 0 {
                    0
                } else {
                    self.read_ptr(l1, (rel % PTRS_PER_BLOCK) as usize)?
                }
            }
        } else if logical < TRIPLE_LIMIT {
            let tind = meta.raw.block[14];
            if tind == 0 {
                0
            } else {
                let rel = logical - DOUBLE_LIMIT;
                let per_l2 = PTRS_PER_BLOCK * PTRS_PER_BLOCK;
                let l2 = self.read_ptr(tind, (rel / per_l2) as usize)?;
                if l2 == 0 {
                    0
                } else {
                    let rem = rel % per_l2;
                    let l1 = self.read_ptr(l2, (rem / PTRS_PER_BLOCK) as usize)?;
                    if l1 == 0 {
                        0
                    } else {
                        self.read_ptr(l1, (rem % PTRS_PER_BLOCK) as usize)?
                    }
                }
            }
        } else {
            return Err(Errno::EFBIG);
        };

        if phys != 0 {
            if let Some((l_start, p_start, len)) = meta.extent_hint
                && logical == l_start + u64::from(len)
                && phys == p_start + len
                && len < u32::MAX
            {
                meta.extent_hint = Some((l_start, p_start, len + 1));
            } else {
                meta.extent_hint = Some((logical, phys, 1));
            }
        }
        Ok(phys)
    }

    fn read_ptr(&self, block: u32, index: usize) -> FsResult<u32> {
        self.fs
            .block_cache
            .read_block(u64::from(block), |blk| read_u32(blk, index * 4))
    }

    fn write_ptr(&self, block: u32, index: usize, value: u32) -> FsResult<()> {
        self.fs.block_cache.modify_block(u64::from(block), |blk| {
            write_u32(blk, index * 4, value);
        })
    }

    fn alloc_zeroed_indirect(&self, meta: &mut InodeMeta) -> FsResult<u32> {
        let goal = meta.alloc_goal.map(|g| g.saturating_add(1));
        let blk = self.fs.allocator.alloc_block(&self.fs.block_cache, goal)?;
        self.fs
            .block_cache
            .write_zeroed_block(u64::from(blk), |_| ())?;
        meta.raw.blocks_512 = meta.raw.blocks_512.saturating_add(SECTORS_PER_BLOCK);
        meta.alloc_goal = Some(blk);
        meta.dirty = true;
        Ok(blk)
    }

    /// Ensure logical block `logical` is backed by an allocated physical block,
    /// allocating indirect blocks and the data block if necessary.
    /// Returns `(phys_block, newly_allocated)`.
    fn get_or_alloc_block_locked(
        &self,
        meta: &mut InodeMeta,
        logical: u64,
    ) -> FsResult<(u32, bool)> {
        let existing = self.resolve_block_locked(meta, logical)?;
        if existing != 0 {
            return Ok((existing, false));
        }

        let goal = meta.alloc_goal.map(|g| g.saturating_add(1));
        if logical < DIRECT_BLOCKS {
            let blk = self.fs.allocator.alloc_block(&self.fs.block_cache, goal)?;
            meta.raw.block[logical as usize] = blk;
            meta.raw.blocks_512 = meta.raw.blocks_512.saturating_add(SECTORS_PER_BLOCK);
            meta.alloc_goal = Some(blk);
            meta.dirty = true;
            self.extend_extent_hint(meta, logical, blk);
            return Ok((blk, true));
        }
        if logical < SINGLE_LIMIT {
            if meta.raw.block[12] == 0 {
                meta.raw.block[12] = self.alloc_zeroed_indirect(meta)?;
            }
            let ind = meta.raw.block[12];
            let blk = self.fs.allocator.alloc_block(
                &self.fs.block_cache,
                meta.alloc_goal.map(|g| g.saturating_add(1)),
            )?;
            self.write_ptr(ind, (logical - DIRECT_BLOCKS) as usize, blk)?;
            meta.raw.blocks_512 = meta.raw.blocks_512.saturating_add(SECTORS_PER_BLOCK);
            meta.alloc_goal = Some(blk);
            meta.dirty = true;
            self.extend_extent_hint(meta, logical, blk);
            return Ok((blk, true));
        }
        if logical < DOUBLE_LIMIT {
            if meta.raw.block[13] == 0 {
                meta.raw.block[13] = self.alloc_zeroed_indirect(meta)?;
            }
            let dind = meta.raw.block[13];
            let rel = logical - SINGLE_LIMIT;
            let i1 = (rel / PTRS_PER_BLOCK) as usize;
            let i2 = (rel % PTRS_PER_BLOCK) as usize;
            let mut l1 = self.read_ptr(dind, i1)?;
            if l1 == 0 {
                l1 = self.alloc_zeroed_indirect(meta)?;
                self.write_ptr(dind, i1, l1)?;
            }
            let blk = self.fs.allocator.alloc_block(
                &self.fs.block_cache,
                meta.alloc_goal.map(|g| g.saturating_add(1)),
            )?;
            self.write_ptr(l1, i2, blk)?;
            meta.raw.blocks_512 = meta.raw.blocks_512.saturating_add(SECTORS_PER_BLOCK);
            meta.alloc_goal = Some(blk);
            meta.dirty = true;
            self.extend_extent_hint(meta, logical, blk);
            return Ok((blk, true));
        }
        if logical < TRIPLE_LIMIT {
            if meta.raw.block[14] == 0 {
                meta.raw.block[14] = self.alloc_zeroed_indirect(meta)?;
            }
            let tind = meta.raw.block[14];
            let rel = logical - DOUBLE_LIMIT;
            let per_l2 = PTRS_PER_BLOCK * PTRS_PER_BLOCK;
            let i1 = (rel / per_l2) as usize;
            let rem = rel % per_l2;
            let i2 = (rem / PTRS_PER_BLOCK) as usize;
            let i3 = (rem % PTRS_PER_BLOCK) as usize;
            let mut l2 = self.read_ptr(tind, i1)?;
            if l2 == 0 {
                l2 = self.alloc_zeroed_indirect(meta)?;
                self.write_ptr(tind, i1, l2)?;
            }
            let mut l1 = self.read_ptr(l2, i2)?;
            if l1 == 0 {
                l1 = self.alloc_zeroed_indirect(meta)?;
                self.write_ptr(l2, i2, l1)?;
            }
            let blk = self.fs.allocator.alloc_block(
                &self.fs.block_cache,
                meta.alloc_goal.map(|g| g.saturating_add(1)),
            )?;
            self.write_ptr(l1, i3, blk)?;
            meta.raw.blocks_512 = meta.raw.blocks_512.saturating_add(SECTORS_PER_BLOCK);
            meta.alloc_goal = Some(blk);
            meta.dirty = true;
            self.extend_extent_hint(meta, logical, blk);
            return Ok((blk, true));
        }
        Err(Errno::EFBIG)
    }

    fn extend_extent_hint(&self, meta: &mut InodeMeta, logical: u64, phys: u32) {
        if let Some((l_start, p_start, len)) = meta.extent_hint
            && logical == l_start + u64::from(len)
            && phys == p_start + len
            && len < u32::MAX
        {
            meta.extent_hint = Some((l_start, p_start, len + 1));
        } else {
            meta.extent_hint = Some((logical, phys, 1));
        }
    }

    /// Free all data and indirect blocks at or beyond `keep_blocks` (for `truncate` or `Drop`).
    fn free_blocks_from(&self, meta: &mut InodeMeta, keep_blocks: u64) -> FsResult<()> {
        meta.extent_hint = None;
        // Direct blocks.
        for i in (keep_blocks as usize)..(DIRECT_BLOCKS as usize) {
            let blk = meta.raw.block[i];
            if blk != 0 {
                meta.raw.block[i] = 0;
                self.fs.allocator.free_block(&self.fs.block_cache, blk)?;
                meta.raw.blocks_512 = meta.raw.blocks_512.saturating_sub(SECTORS_PER_BLOCK);
            }
        }
        // Single indirect.
        if meta.raw.block[12] != 0 {
            let start = keep_blocks.saturating_sub(DIRECT_BLOCKS);
            if start < PTRS_PER_BLOCK {
                let empty = self.free_indirect_level(meta, meta.raw.block[12], 1, start)?;
                if empty && start == 0 {
                    let ind = meta.raw.block[12];
                    meta.raw.block[12] = 0;
                    self.fs.allocator.free_block(&self.fs.block_cache, ind)?;
                    meta.raw.blocks_512 = meta.raw.blocks_512.saturating_sub(SECTORS_PER_BLOCK);
                }
            }
        }
        // Double indirect.
        if meta.raw.block[13] != 0 {
            let start = keep_blocks.saturating_sub(SINGLE_LIMIT);
            let span = PTRS_PER_BLOCK * PTRS_PER_BLOCK;
            if start < span {
                let empty = self.free_indirect_level(meta, meta.raw.block[13], 2, start)?;
                if empty && start == 0 {
                    let dind = meta.raw.block[13];
                    meta.raw.block[13] = 0;
                    self.fs.allocator.free_block(&self.fs.block_cache, dind)?;
                    meta.raw.blocks_512 = meta.raw.blocks_512.saturating_sub(SECTORS_PER_BLOCK);
                }
            }
        }
        // Triple indirect.
        if meta.raw.block[14] != 0 {
            let start = keep_blocks.saturating_sub(DOUBLE_LIMIT);
            let span = PTRS_PER_BLOCK * PTRS_PER_BLOCK * PTRS_PER_BLOCK;
            if start < span {
                let empty = self.free_indirect_level(meta, meta.raw.block[14], 3, start)?;
                if empty && start == 0 {
                    let tind = meta.raw.block[14];
                    meta.raw.block[14] = 0;
                    self.fs.allocator.free_block(&self.fs.block_cache, tind)?;
                    meta.raw.blocks_512 = meta.raw.blocks_512.saturating_sub(SECTORS_PER_BLOCK);
                }
            }
        }
        meta.alloc_goal = None;
        meta.dirty = true;
        Ok(())
    }

    /// Recursively free entries in an indirect block of depth `level` (1=single,
    /// 2=double, 3=triple) starting at logical offset `start_rel` within this subtree.
    /// Returns `true` if every pointer in this indirect block is now zero.
    fn free_indirect_level(
        &self,
        meta: &mut InodeMeta,
        ind_blk: u32,
        level: u8,
        start_rel: u64,
    ) -> FsResult<bool> {
        let child_span = match level {
            1 => 1u64,
            2 => PTRS_PER_BLOCK,
            3 => PTRS_PER_BLOCK * PTRS_PER_BLOCK,
            _ => unreachable!(),
        };
        let first_idx = (start_rel / child_span) as usize;
        let mut ptrs = [0u32; 1024];
        self.fs.block_cache.read_block(u64::from(ind_blk), |blk| {
            for (i, slot) in ptrs.iter_mut().enumerate() {
                *slot = read_u32(blk, i * 4);
            }
        })?;

        let mut modified = false;
        for (i, slot) in ptrs.iter_mut().enumerate().skip(first_idx) {
            let child = *slot;
            if child == 0 {
                continue;
            }
            let child_start = if i == first_idx {
                start_rel % child_span
            } else {
                0
            };
            if level == 1 {
                *slot = 0;
                modified = true;
                self.fs.allocator.free_block(&self.fs.block_cache, child)?;
                meta.raw.blocks_512 = meta.raw.blocks_512.saturating_sub(SECTORS_PER_BLOCK);
            } else {
                let child_empty = self.free_indirect_level(meta, child, level - 1, child_start)?;
                if child_empty && child_start == 0 {
                    *slot = 0;
                    modified = true;
                    self.fs.allocator.free_block(&self.fs.block_cache, child)?;
                    meta.raw.blocks_512 = meta.raw.blocks_512.saturating_sub(SECTORS_PER_BLOCK);
                }
            }
        }

        if modified {
            self.fs
                .block_cache
                .modify_block(u64::from(ind_blk), |blk| {
                    for (i, &p) in ptrs.iter().enumerate() {
                        write_u32(blk, i * 4, p);
                    }
                })?;
        }
        Ok(ptrs.iter().all(|&p| p == 0))
    }

    /// Fetch (or demand-load) file page `page_idx` from the shared `PageCache`.
    /// Used by `read_at`, `mmap`, and demand-paged `execve`.
    pub fn get_page(&self, page_idx: u64) -> FsResult<Arc<CachedPage>> {
        self.fs
            .page_cache
            .get_or_load(u64::from(self.ino), page_idx, false, |dst| {
                let phys = self.resolve_block(page_idx)?;
                if phys == 0 {
                    dst.fill(0);
                    return Ok(());
                }
                let dev_lba = u64::from(phys) * self.fs.dev_blocks_per_page;
                self.fs.device.read_blocks(dev_lba, dst)
            })
    }

    /// Fetch file page `page_idx` for a writable `MAP_SHARED` mapping: ensures
    /// the backing ext2 block is allocated (e.g. after `ftruncate`) and marks
    /// the cached page dirty so writeback / `fsync` persists modifications.
    pub fn get_page_writable(&self, page_idx: u64) -> FsResult<Arc<CachedPage>> {
        self.ensure_writable()?;
        let (phys, newly_allocated) = {
            let mut meta = self.meta.lock();
            if meta.raw.kind() != InodeKind::File {
                return Err(Errno::EISDIR);
            }
            self.get_or_alloc_block_locked(&mut meta, page_idx)?
        };
        let page = self.fs.page_cache.get_or_load(
            u64::from(self.ino),
            page_idx,
            newly_allocated,
            |dst| {
                let dev_lba = u64::from(phys) * self.fs.dev_blocks_per_page;
                self.fs.device.read_blocks(dev_lba, dst)
            },
        )?;
        page.mark_dirty();
        self.fs.mark_inode_dirty(self.ino);
        crate::fs::cache::balance_dirty_pages();
        Ok(page)
    }

    /// Directory entry lookup helper (caller holds `self.meta` or calls on dir).
    /// Lazily builds an in-memory `dir_index` once a directory exceeds 1 block.
    fn dir_find_locked(&self, meta: &mut InodeMeta, name: &str) -> FsResult<Option<u32>> {
        if let Some(index) = &meta.dir_index {
            return Ok(index.get(name).copied());
        }
        let dir_blocks = meta.raw.size.div_ceil(EXT2_BLOCK_SIZE as u64);
        if dir_blocks > 1 {
            let mut index = BTreeMap::new();
            for blk_idx in 0..dir_blocks {
                let phys = self.resolve_block_locked(meta, blk_idx)?;
                if phys == 0 {
                    continue;
                }
                self.fs.block_cache.read_block(u64::from(phys), |blk| {
                    let mut off = 0usize;
                    while off + 8 <= EXT2_BLOCK_SIZE {
                        let ino = read_u32(blk, off);
                        let rec_len = usize::from(read_u16(blk, off + 4));
                        let name_len = usize::from(blk[off + 6]);
                        if rec_len < 8 || off + rec_len > EXT2_BLOCK_SIZE {
                            break;
                        }
                        if ino != 0
                            && off + 8 + name_len <= EXT2_BLOCK_SIZE
                            && let Ok(entry_name) =
                                core::str::from_utf8(&blk[off + 8..off + 8 + name_len])
                        {
                            index.insert(entry_name.to_string(), ino);
                        }
                        off += rec_len;
                    }
                })?;
            }
            let result = index.get(name).copied();
            meta.dir_index = Some(index);
            return Ok(result);
        }
        let target = name.as_bytes();
        for blk_idx in 0..dir_blocks {
            let phys = self.resolve_block_locked(meta, blk_idx)?;
            if phys == 0 {
                continue;
            }
            let found = self.fs.block_cache.read_block(u64::from(phys), |blk| {
                let mut off = 0usize;
                while off + 8 <= EXT2_BLOCK_SIZE {
                    let ino = read_u32(blk, off);
                    let rec_len = usize::from(read_u16(blk, off + 4));
                    let name_len = usize::from(blk[off + 6]);
                    if rec_len < 8 || off + rec_len > EXT2_BLOCK_SIZE {
                        break;
                    }
                    if ino != 0
                        && off + 8 + name_len <= EXT2_BLOCK_SIZE
                        && &blk[off + 8..off + 8 + name_len] == target
                    {
                        return Some(ino);
                    }
                    off += rec_len;
                }
                None
            })?;
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// Insert `(name, child_ino, child_kind)` into this directory, reusing slack
    /// space in an existing record or allocating a new directory block.
    fn dir_insert_locked(
        &self,
        meta: &mut InodeMeta,
        name: &str,
        child_ino: u32,
        child_kind: InodeKind,
    ) -> FsResult<()> {
        let needed = dir_rec_len(name.len());
        let ft = if self.fs.has_filetype {
            kind_to_ft(child_kind)
        } else {
            0
        };
        let dir_blocks = meta.raw.size.div_ceil(EXT2_BLOCK_SIZE as u64);
        for blk_idx in 0..dir_blocks {
            let phys = self.resolve_block_locked(meta, blk_idx)?;
            if phys == 0 {
                continue;
            }
            let inserted = self.fs.block_cache.modify_block(u64::from(phys), |blk| {
                let mut off = 0usize;
                while off + 8 <= EXT2_BLOCK_SIZE {
                    let ino = read_u32(blk, off);
                    let rec_len = usize::from(read_u16(blk, off + 4));
                    let name_len = usize::from(blk[off + 6]);
                    if rec_len < 8 || off + rec_len > EXT2_BLOCK_SIZE {
                        break;
                    }
                    if ino == 0 && rec_len >= needed {
                        write_u32(blk, off, child_ino);
                        blk[off + 6] = name.len() as u8;
                        blk[off + 7] = ft;
                        blk[off + 8..off + 8 + name.len()].copy_from_slice(name.as_bytes());
                        return true;
                    }
                    let actual = if ino == 0 { 0 } else { dir_rec_len(name_len) };
                    let slack = rec_len.saturating_sub(actual);
                    if ino != 0 && slack >= needed {
                        // Split this entry into [existing: actual] + [new: slack].
                        write_u16(blk, off + 4, actual as u16);
                        let new_off = off + actual;
                        write_u32(blk, new_off, child_ino);
                        write_u16(blk, new_off + 4, slack as u16);
                        blk[new_off + 6] = name.len() as u8;
                        blk[new_off + 7] = ft;
                        blk[new_off + 8..new_off + 8 + name.len()].copy_from_slice(name.as_bytes());
                        return true;
                    }
                    off += rec_len;
                }
                false
            })?;
            if inserted {
                if let Some(index) = &mut meta.dir_index {
                    index.insert(name.to_string(), child_ino);
                }
                meta.raw.mtime = self.fs.now_secs();
                meta.raw.ctime = meta.raw.mtime;
                meta.dirty = true;
                self.fs.mark_inode_dirty(self.ino);
                return Ok(());
            }
        }

        // Allocate a fresh directory block.
        let (phys, _) = self.get_or_alloc_block_locked(meta, dir_blocks)?;
        self.fs
            .block_cache
            .write_zeroed_block(u64::from(phys), |blk| {
                write_u32(blk, 0, child_ino);
                write_u16(blk, 4, EXT2_BLOCK_SIZE as u16);
                blk[6] = name.len() as u8;
                blk[7] = ft;
                blk[8..8 + name.len()].copy_from_slice(name.as_bytes());
            })?;
        meta.raw.size = (dir_blocks + 1) * EXT2_BLOCK_SIZE as u64;
        if let Some(index) = &mut meta.dir_index {
            index.insert(name.to_string(), child_ino);
        }
        meta.raw.mtime = self.fs.now_secs();
        meta.raw.ctime = meta.raw.mtime;
        meta.dirty = true;
        self.fs.mark_inode_dirty(self.ino);
        Ok(())
    }

    /// Remove `name` from this directory, coalescing `rec_len` with the previous
    /// entry when possible. Returns the removed entry's inode number.
    fn dir_remove_locked(&self, meta: &mut InodeMeta, name: &str) -> FsResult<u32> {
        let dir_blocks = meta.raw.size.div_ceil(EXT2_BLOCK_SIZE as u64);
        let target = name.as_bytes();
        for blk_idx in 0..dir_blocks {
            let phys = self.resolve_block_locked(meta, blk_idx)?;
            if phys == 0 {
                continue;
            }
            let removed = self.fs.block_cache.modify_block(u64::from(phys), |blk| {
                let mut off = 0usize;
                let mut prev_off: Option<usize> = None;
                while off + 8 <= EXT2_BLOCK_SIZE {
                    let ino = read_u32(blk, off);
                    let rec_len = usize::from(read_u16(blk, off + 4));
                    let name_len = usize::from(blk[off + 6]);
                    if rec_len < 8 || off + rec_len > EXT2_BLOCK_SIZE {
                        break;
                    }
                    if ino != 0
                        && off + 8 + name_len <= EXT2_BLOCK_SIZE
                        && &blk[off + 8..off + 8 + name_len] == target
                    {
                        if let Some(p_off) = prev_off {
                            let prev_len = usize::from(read_u16(blk, p_off + 4));
                            write_u16(blk, p_off + 4, (prev_len + rec_len) as u16);
                        } else {
                            write_u32(blk, off, 0);
                        }
                        return Some(ino);
                    }
                    prev_off = Some(off);
                    off += rec_len;
                }
                None
            })?;
            if let Some(ino) = removed {
                if let Some(index) = &mut meta.dir_index {
                    index.remove(name);
                }
                meta.raw.mtime = self.fs.now_secs();
                meta.raw.ctime = meta.raw.mtime;
                meta.dirty = true;
                self.fs.mark_inode_dirty(self.ino);
                return Ok(ino);
            }
        }
        Err(Errno::ENOENT)
    }

    /// Replace an existing directory entry's target inode & file type in place
    /// (used for atomic `rename` overwrites).
    fn dir_replace_locked(
        &self,
        meta: &mut InodeMeta,
        name: &str,
        new_ino: u32,
        new_kind: InodeKind,
    ) -> FsResult<u32> {
        let dir_blocks = meta.raw.size.div_ceil(EXT2_BLOCK_SIZE as u64);
        let target = name.as_bytes();
        let ft = if self.fs.has_filetype {
            kind_to_ft(new_kind)
        } else {
            0
        };
        for blk_idx in 0..dir_blocks {
            let phys = self.resolve_block_locked(meta, blk_idx)?;
            if phys == 0 {
                continue;
            }
            let replaced = self.fs.block_cache.modify_block(u64::from(phys), |blk| {
                let mut off = 0usize;
                while off + 8 <= EXT2_BLOCK_SIZE {
                    let ino = read_u32(blk, off);
                    let rec_len = usize::from(read_u16(blk, off + 4));
                    let name_len = usize::from(blk[off + 6]);
                    if rec_len < 8 || off + rec_len > EXT2_BLOCK_SIZE {
                        break;
                    }
                    if ino != 0
                        && off + 8 + name_len <= EXT2_BLOCK_SIZE
                        && &blk[off + 8..off + 8 + name_len] == target
                    {
                        write_u32(blk, off, new_ino);
                        blk[off + 7] = ft;
                        return Some(ino);
                    }
                    off += rec_len;
                }
                None
            })?;
            if let Some(old_ino) = replaced {
                if let Some(index) = &mut meta.dir_index {
                    index.insert(name.to_string(), new_ino);
                }
                meta.raw.mtime = self.fs.now_secs();
                meta.raw.ctime = meta.raw.mtime;
                meta.dirty = true;
                self.fs.mark_inode_dirty(self.ino);
                return Ok(old_ino);
            }
        }
        Err(Errno::ENOENT)
    }

    fn dir_is_empty_locked(&self, meta: &mut InodeMeta) -> FsResult<bool> {
        let dir_blocks = meta.raw.size.div_ceil(EXT2_BLOCK_SIZE as u64);
        for blk_idx in 0..dir_blocks {
            let phys = self.resolve_block_locked(meta, blk_idx)?;
            if phys == 0 {
                continue;
            }
            let has_other = self.fs.block_cache.read_block(u64::from(phys), |blk| {
                let mut off = 0usize;
                while off + 8 <= EXT2_BLOCK_SIZE {
                    let ino = read_u32(blk, off);
                    let rec_len = usize::from(read_u16(blk, off + 4));
                    let name_len = usize::from(blk[off + 6]);
                    if rec_len < 8 || off + rec_len > EXT2_BLOCK_SIZE {
                        break;
                    }
                    if ino != 0 && off + 8 + name_len <= EXT2_BLOCK_SIZE {
                        let name = &blk[off + 8..off + 8 + name_len];
                        if name != b"." && name != b".." {
                            return true;
                        }
                    }
                    off += rec_len;
                }
                false
            })?;
            if has_other {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn dir_set_dotdot_locked(&self, meta: &mut InodeMeta, parent_ino: u32) -> FsResult<()> {
        let phys = self.resolve_block_locked(meta, 0)?;
        if phys == 0 {
            return Err(Errno::EIO);
        }
        self.fs.block_cache.modify_block(u64::from(phys), |blk| {
            let mut off = 0usize;
            while off + 8 <= EXT2_BLOCK_SIZE {
                let ino = read_u32(blk, off);
                let rec_len = usize::from(read_u16(blk, off + 4));
                let name_len = usize::from(blk[off + 6]);
                if rec_len < 8 || off + rec_len > EXT2_BLOCK_SIZE {
                    break;
                }
                if ino != 0
                    && off + 8 + name_len <= EXT2_BLOCK_SIZE
                    && &blk[off + 8..off + 8 + name_len] == b".."
                {
                    write_u32(blk, off, parent_ino);
                    return;
                }
                off += rec_len;
            }
        })
    }

    fn dir_parent_ino(&self) -> FsResult<u32> {
        let mut meta = self.meta.lock();
        self.dir_find_locked(&mut meta, "..")?.ok_or(Errno::EIO)
    }

    /// Check whether `ancestor_ino` is an ancestor of `descendant_ino` (walking `..`).
    fn is_ancestor(&self, ancestor_ino: u32, mut cur_ino: u32) -> FsResult<bool> {
        for _ in 0..4096 {
            if cur_ino == ancestor_ino {
                return Ok(true);
            }
            if cur_ino == EXT2_ROOT_INO {
                return Ok(false);
            }
            let cur = self.fs.load_inode(cur_ino)?;
            let parent = cur.dir_parent_ino()?;
            if parent == cur_ino {
                return Ok(false);
            }
            cur_ino = parent;
        }
        Err(Errno::ELOOP)
    }

    fn ensure_writable(&self) -> FsResult<()> {
        if self.fs.read_only {
            Err(Errno::EROFS)
        } else {
            Ok(())
        }
    }
}

impl Drop for Ext2Inode {
    fn drop(&mut self) {
        let mut meta = self.meta.lock();
        if meta.raw.links_count == 0 && !self.fs.read_only {
            let is_dir = meta.raw.kind() == InodeKind::Directory;
            let is_inline_symlink = meta.raw.kind() == InodeKind::Symlink
                && meta.raw.blocks_512 == 0
                && meta.raw.size <= 60;
            self.fs.page_cache.invalidate_inode(u64::from(self.ino));
            if !is_inline_symlink {
                let _ = self.free_blocks_from(&mut meta, 0);
            }
            meta.raw.mode = 0;
            meta.raw.size = 0;
            meta.raw.blocks_512 = 0;
            meta.raw.block = [0; 15];
            let now = self.fs.now_secs();
            // Avoid small non-zero dtime values that e2fsck interprets as orphan list pointers.
            meta.raw.dtime = if now != 0 { now } else { 1_700_000_000 };
            let _ = self.fs.write_raw_inode(self.ino, &meta.raw);
            meta.dirty = false;
            let _ = self
                .fs
                .allocator
                .free_inode(&self.fs.block_cache, self.ino, is_dir);
        } else if meta.dirty && !self.fs.read_only {
            let _ = self.fs.write_raw_inode(self.ino, &meta.raw);
            meta.dirty = false;
        }
    }
}

impl Inode for Ext2Inode {
    fn stat(&self) -> Stat {
        let meta = self.meta.lock();
        Stat {
            ino: u64::from(self.ino),
            fs_id: self.fs.fs_id,
            kind: meta.raw.kind(),
            size: meta.raw.size,
            nlink: u32::from(meta.raw.links_count),
            mtime_ns: u64::from(meta.raw.mtime).saturating_mul(1_000_000_000),
            permissions: Permissions {
                uid: meta.raw.uid,
                gid: meta.raw.gid,
                mode: meta.raw.mode & crate::fs::credentials::MODE_MASK,
            },
        }
    }

    fn update_permissions(
        &self,
        change: &dyn Fn(&mut Permissions) -> FsResult<()>,
    ) -> FsResult<()> {
        self.ensure_writable()?;
        let mut meta = self.meta.lock();
        let mut perms = Permissions {
            uid: meta.raw.uid,
            gid: meta.raw.gid,
            mode: meta.raw.mode & crate::fs::credentials::MODE_MASK,
        };
        change(&mut perms)?;
        meta.raw.uid = perms.uid;
        meta.raw.gid = perms.gid;
        meta.raw.mode = (meta.raw.mode & S_IFMT) | (perms.mode & crate::fs::credentials::MODE_MASK);
        meta.raw.ctime = self.fs.now_secs();
        meta.dirty = true;
        self.fs.mark_inode_dirty(self.ino);
        Ok(())
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let size = {
            let meta = self.meta.lock();
            if meta.raw.kind() != InodeKind::File {
                return Err(Errno::EISDIR);
            }
            meta.raw.size
        };
        if offset >= size || buf.is_empty() {
            return Ok(0);
        }
        let to_read = (buf.len() as u64).min(size - offset) as usize;
        let mut done = 0usize;
        while done < to_read {
            let pos = offset + done as u64;
            let page_idx = pos / CACHE_PAGE_SIZE as u64;
            let off_in_page = (pos % CACHE_PAGE_SIZE as u64) as usize;
            let take = (CACHE_PAGE_SIZE - off_in_page).min(to_read - done);
            let page = self.get_page(page_idx)?;
            page.with_read(|src| {
                buf[done..done + take].copy_from_slice(&src[off_in_page..off_in_page + take]);
            })?;
            done += take;
        }
        Ok(to_read)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> FsResult<usize> {
        self.ensure_writable()?;
        if buf.is_empty() {
            let meta = self.meta.lock();
            if meta.raw.kind() != InodeKind::File {
                return Err(Errno::EISDIR);
            }
            return Ok(0);
        }
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset.checked_add(done as u64).ok_or(Errno::EFBIG)?;
            let page_idx = pos / CACHE_PAGE_SIZE as u64;
            let off_in_page = (pos % CACHE_PAGE_SIZE as u64) as usize;
            let take = (CACHE_PAGE_SIZE - off_in_page).min(buf.len() - done);

            // Ensure the physical block is allocated now so ENOSPC is accurate on write().
            let (phys, newly_allocated) = {
                let mut meta = self.meta.lock();
                if meta.raw.kind() != InodeKind::File {
                    return Err(Errno::EISDIR);
                }
                self.get_or_alloc_block_locked(&mut meta, page_idx)?
            };

            let skip_load = newly_allocated || (off_in_page == 0 && take == CACHE_PAGE_SIZE);
            let page = self.fs.page_cache.get_or_load(
                u64::from(self.ino),
                page_idx,
                skip_load,
                |dst| {
                    let dev_lba = u64::from(phys) * self.fs.dev_blocks_per_page;
                    self.fs.device.read_blocks(dev_lba, dst)
                },
            )?;
            page.with_write(|dst| {
                dst[off_in_page..off_in_page + take].copy_from_slice(&buf[done..done + take]);
            })?;
            done += take;
        }

        let new_end = offset + done as u64;
        let mut meta = self.meta.lock();
        if new_end > meta.raw.size {
            meta.raw.size = new_end;
            if new_end >= (1u64 << 31) {
                self.fs.note_large_file()?;
            }
        }
        let now = self.fs.now_secs();
        meta.raw.mtime = now;
        meta.raw.ctime = now;
        meta.dirty = true;
        self.fs.mark_inode_dirty(self.ino);
        drop(meta);
        crate::fs::cache::balance_dirty_pages();
        Ok(done)
    }

    fn truncate(&self, size: u64) -> FsResult<()> {
        self.ensure_writable()?;
        let mut meta = self.meta.lock();
        if meta.raw.kind() != InodeKind::File {
            return Err(Errno::EINVAL);
        }
        let old_size = meta.raw.size;
        if size < old_size {
            self.fs.page_cache.truncate(u64::from(self.ino), size);
            let keep_blocks = size.div_ceil(EXT2_BLOCK_SIZE as u64);
            self.free_blocks_from(&mut meta, keep_blocks)?;
        }
        meta.raw.size = size;
        if size >= (1u64 << 31) {
            self.fs.note_large_file()?;
        }
        let now = self.fs.now_secs();
        meta.raw.mtime = now;
        meta.raw.ctime = now;
        meta.dirty = true;
        self.fs.mark_inode_dirty(self.ino);
        Ok(())
    }

    fn lookup(&self, name: &str) -> FsResult<Arc<dyn Inode>> {
        let child_ino = {
            let mut meta = self.meta.lock();
            if meta.raw.kind() != InodeKind::Directory {
                return Err(Errno::ENOTDIR);
            }
            self.dir_find_locked(&mut meta, name)?
                .ok_or(Errno::ENOENT)?
        };
        let child = self.fs.load_inode(child_ino)?;
        Ok(child)
    }

    fn create(
        &self,
        name: &str,
        kind: InodeKind,
        permissions: Permissions,
    ) -> FsResult<Arc<dyn Inode>> {
        self.ensure_writable()?;
        check_name(name)?;
        if !matches!(kind, InodeKind::File | InodeKind::Directory) {
            return Err(Errno::EINVAL);
        }
        let is_dir = kind == InodeKind::Directory;
        let mut meta = self.meta.lock();
        if meta.raw.kind() != InodeKind::Directory {
            return Err(Errno::ENOTDIR);
        }
        if self.dir_find_locked(&mut meta, name)?.is_some() {
            return Err(Errno::EEXIST);
        }

        let parent_group = self.fs.allocator.inode_group(self.ino);
        let new_ino = self
            .fs
            .allocator
            .alloc_inode(&self.fs.block_cache, parent_group, is_dir)?;
        let now = self.fs.now_secs();
        let mut raw = RawInode {
            mode: kind_to_mode(kind) | (permissions.mode & crate::fs::credentials::MODE_MASK),
            uid: permissions.uid,
            gid: permissions.gid,
            size: 0,
            atime: now,
            ctime: now,
            mtime: now,
            dtime: 0,
            links_count: if is_dir { 2 } else { 1 },
            blocks_512: 0,
            flags: 0,
            block: [0; 15],
            generation: 0,
        };

        if is_dir {
            // Allocate initial directory block containing `.` and `..`.
            let dir_blk = match self.fs.allocator.alloc_block(&self.fs.block_cache, None) {
                Ok(b) => b,
                Err(e) => {
                    let _ = self
                        .fs
                        .allocator
                        .free_inode(&self.fs.block_cache, new_ino, true);
                    return Err(e);
                }
            };
            let ft_dir = if self.fs.has_filetype {
                kind_to_ft(InodeKind::Directory)
            } else {
                0
            };
            self.fs
                .block_cache
                .write_zeroed_block(u64::from(dir_blk), |blk| {
                    // "." at offset 0 (rec_len = 12)
                    write_u32(blk, 0, new_ino);
                    write_u16(blk, 4, 12);
                    blk[6] = 1;
                    blk[7] = ft_dir;
                    blk[8] = b'.';
                    // ".." at offset 12 (rec_len = 4096 - 12)
                    write_u32(blk, 12, self.ino);
                    write_u16(blk, 16, (EXT2_BLOCK_SIZE - 12) as u16);
                    blk[18] = 2;
                    blk[19] = ft_dir;
                    blk[20] = b'.';
                    blk[21] = b'.';
                })?;
            raw.size = EXT2_BLOCK_SIZE as u64;
            raw.blocks_512 = SECTORS_PER_BLOCK;
            raw.block[0] = dir_blk;
        }

        self.fs.write_raw_inode(new_ino, &raw)?;
        let child = self.fs.register_new_inode(new_ino, raw);
        if let Err(e) = self.dir_insert_locked(&mut meta, name, new_ino, kind) {
            child.meta.lock().raw.links_count = 0;
            return Err(e);
        }
        if is_dir {
            meta.raw.links_count = meta.raw.links_count.saturating_add(1);
            meta.dirty = true;
            self.fs.mark_inode_dirty(self.ino);
        }
        Ok(child)
    }

    fn symlink(
        &self,
        name: &str,
        target: &str,
        permissions: Permissions,
    ) -> FsResult<Arc<dyn Inode>> {
        self.ensure_writable()?;
        check_name(name)?;
        if target.len() > EXT2_BLOCK_SIZE {
            return Err(Errno::ENAMETOOLONG);
        }
        let mut meta = self.meta.lock();
        if meta.raw.kind() != InodeKind::Directory {
            return Err(Errno::ENOTDIR);
        }
        if self.dir_find_locked(&mut meta, name)?.is_some() {
            return Err(Errno::EEXIST);
        }
        let parent_group = self.fs.allocator.inode_group(self.ino);
        let new_ino = self
            .fs
            .allocator
            .alloc_inode(&self.fs.block_cache, parent_group, false)?;
        let now = self.fs.now_secs();
        let mut raw = RawInode {
            mode: kind_to_mode(InodeKind::Symlink) | (permissions.mode & 0o777),
            uid: permissions.uid,
            gid: permissions.gid,
            size: target.len() as u64,
            atime: now,
            ctime: now,
            mtime: now,
            dtime: 0,
            links_count: 1,
            blocks_512: 0,
            flags: 0,
            block: [0; 15],
            generation: 0,
        };
        if target.len() <= 60 {
            raw.set_inline_symlink_bytes(target.as_bytes());
        } else {
            let blk = match self.fs.allocator.alloc_block(&self.fs.block_cache, None) {
                Ok(b) => b,
                Err(e) => {
                    let _ = self
                        .fs
                        .allocator
                        .free_inode(&self.fs.block_cache, new_ino, false);
                    return Err(e);
                }
            };
            self.fs
                .block_cache
                .write_zeroed_block(u64::from(blk), |buf| {
                    buf[..target.len()].copy_from_slice(target.as_bytes());
                })?;
            raw.block[0] = blk;
            raw.blocks_512 = SECTORS_PER_BLOCK;
        }
        self.fs.write_raw_inode(new_ino, &raw)?;
        let child = self.fs.register_new_inode(new_ino, raw);
        if let Err(e) = self.dir_insert_locked(&mut meta, name, new_ino, InodeKind::Symlink) {
            child.meta.lock().raw.links_count = 0;
            return Err(e);
        }
        Ok(child)
    }

    fn readlink(&self) -> FsResult<String> {
        let mut meta = self.meta.lock();
        if meta.raw.kind() != InodeKind::Symlink {
            return Err(Errno::EINVAL);
        }
        let len = meta.raw.size as usize;
        if len <= 60 && meta.raw.blocks_512 == 0 {
            let bytes = meta.raw.inline_symlink_bytes();
            let s = core::str::from_utf8(&bytes[..len]).map_err(|_| Errno::EIO)?;
            return Ok(s.to_string());
        }
        if len > EXT2_BLOCK_SIZE {
            return Err(Errno::EIO);
        }
        let phys = self.resolve_block_locked(&mut meta, 0)?;
        if phys == 0 {
            return Err(Errno::EIO);
        }
        self.fs.block_cache.read_block(u64::from(phys), |blk| {
            let s = core::str::from_utf8(&blk[..len]).map_err(|_| Errno::EIO)?;
            Ok(s.to_string())
        })?
    }

    fn link(&self, name: &str, target: &Arc<dyn Inode>) -> FsResult<()> {
        self.ensure_writable()?;
        check_name(name)?;
        let target_ext2 = target
            .as_any()
            .downcast_ref::<Ext2Inode>()
            .ok_or(Errno::EXDEV)?;
        if target_ext2.fs.fs_id != self.fs.fs_id {
            return Err(Errno::EXDEV);
        }
        let mut meta = self.meta.lock();
        if meta.raw.kind() != InodeKind::Directory {
            return Err(Errno::ENOTDIR);
        }
        if self.dir_find_locked(&mut meta, name)?.is_some() {
            return Err(Errno::EEXIST);
        }
        let mut tmeta = target_ext2.meta.lock();
        if tmeta.raw.kind() == InodeKind::Directory {
            return Err(Errno::EPERM);
        }
        if tmeta.raw.links_count == u16::MAX {
            return Err(Errno::EMLINK);
        }
        let kind = tmeta.raw.kind();
        self.dir_insert_locked(&mut meta, name, target_ext2.ino, kind)?;
        tmeta.raw.links_count += 1;
        tmeta.raw.ctime = self.fs.now_secs();
        tmeta.dirty = true;
        self.fs.mark_inode_dirty(target_ext2.ino);
        Ok(())
    }

    fn unlink(&self, name: &str) -> FsResult<()> {
        self.ensure_writable()?;
        let mut meta = self.meta.lock();
        if meta.raw.kind() != InodeKind::Directory {
            return Err(Errno::ENOTDIR);
        }
        let child_ino = self
            .dir_find_locked(&mut meta, name)?
            .ok_or(Errno::ENOENT)?;
        let child = self.fs.load_inode(child_ino)?;
        {
            let mut cmeta = child.meta.lock();
            if cmeta.raw.kind() == InodeKind::Directory {
                return Err(Errno::EISDIR);
            }
            self.dir_remove_locked(&mut meta, name)?;
            cmeta.raw.links_count = cmeta.raw.links_count.saturating_sub(1);
            cmeta.raw.ctime = self.fs.now_secs();
            cmeta.dirty = true;
            if cmeta.raw.links_count == 0 {
                self.fs.evict_from_icache(child_ino);
            } else {
                self.fs.mark_inode_dirty(child_ino);
            }
        }
        Ok(())
    }

    fn rmdir(&self, name: &str) -> FsResult<()> {
        self.ensure_writable()?;
        if name == "." || name == ".." {
            return Err(Errno::EINVAL);
        }
        let mut meta = self.meta.lock();
        if meta.raw.kind() != InodeKind::Directory {
            return Err(Errno::ENOTDIR);
        }
        let child_ino = self
            .dir_find_locked(&mut meta, name)?
            .ok_or(Errno::ENOENT)?;
        let child = self.fs.load_inode(child_ino)?;
        {
            let mut cmeta = child.meta.lock();
            if cmeta.raw.kind() != InodeKind::Directory {
                return Err(Errno::ENOTDIR);
            }
            if !child.dir_is_empty_locked(&mut cmeta)? {
                return Err(Errno::ENOTEMPTY);
            }
            self.dir_remove_locked(&mut meta, name)?;
            meta.raw.links_count = meta.raw.links_count.saturating_sub(1);
            meta.dirty = true;
            self.fs.mark_inode_dirty(self.ino);

            cmeta.raw.links_count = 0;
            cmeta.dirty = true;
            self.fs.evict_from_icache(child_ino);
        }
        Ok(())
    }

    fn rename(&self, old: &str, new_dir: &Arc<dyn Inode>, new: &str) -> FsResult<()> {
        self.ensure_writable()?;
        check_name(old)?;
        check_name(new)?;
        let dst = new_dir
            .as_any()
            .downcast_ref::<Ext2Inode>()
            .ok_or(Errno::EXDEV)?;
        if dst.fs.fs_id != self.fs.fs_id {
            return Err(Errno::EXDEV);
        }
        if self.ino == dst.ino && old == new {
            let mut meta = self.meta.lock();
            self.dir_find_locked(&mut meta, old)?.ok_or(Errno::ENOENT)?;
            return Ok(());
        }

        let _rename_guard = self.fs.rename_lock.lock();

        // Check source exists first, and if cross-dir directory move, verify non-ancestry.
        let src_ino = {
            let mut meta = self.meta.lock();
            if meta.raw.kind() != InodeKind::Directory {
                return Err(Errno::ENOTDIR);
            }
            self.dir_find_locked(&mut meta, old)?.ok_or(Errno::ENOENT)?
        };
        let src_inode = self.fs.load_inode(src_ino)?;
        let src_kind = src_inode.meta.lock().raw.kind();
        if src_kind == InodeKind::Directory
            && self.ino != dst.ino
            && self.is_ancestor(src_ino, dst.ino)?
        {
            return Err(Errno::EINVAL);
        }

        // Lock source and destination directories in deterministic inode order.
        if self.ino == dst.ino {
            let mut meta = self.meta.lock();
            let existing = self.dir_find_locked(&mut meta, new)?;
            if let Some(target_ino) = existing {
                if target_ino == src_ino {
                    return Ok(());
                }
                let target_inode = self.fs.load_inode(target_ino)?;
                let mut tmeta = target_inode.meta.lock();
                match (src_kind, tmeta.raw.kind()) {
                    (InodeKind::Directory, InodeKind::Directory) => {
                        if !target_inode.dir_is_empty_locked(&mut tmeta)? {
                            return Err(Errno::ENOTEMPTY);
                        }
                        self.dir_replace_locked(&mut meta, new, src_ino, src_kind)?;
                        self.dir_remove_locked(&mut meta, old)?;
                        meta.raw.links_count = meta.raw.links_count.saturating_sub(1);
                        tmeta.raw.links_count = 0;
                        tmeta.dirty = true;
                        self.fs.evict_from_icache(target_ino);
                    }
                    (InodeKind::Directory, _) => return Err(Errno::ENOTDIR),
                    (_, InodeKind::Directory) => return Err(Errno::EISDIR),
                    _ => {
                        self.dir_replace_locked(&mut meta, new, src_ino, src_kind)?;
                        self.dir_remove_locked(&mut meta, old)?;
                        tmeta.raw.links_count = tmeta.raw.links_count.saturating_sub(1);
                        tmeta.dirty = true;
                        if tmeta.raw.links_count == 0 {
                            self.fs.evict_from_icache(target_ino);
                        } else {
                            self.fs.mark_inode_dirty(target_ino);
                        }
                    }
                }
            } else {
                self.dir_insert_locked(&mut meta, new, src_ino, src_kind)?;
                self.dir_remove_locked(&mut meta, old)?;
            }
            return Ok(());
        }

        // Cross-directory rename: lock lower inode first.
        let (mut src_dir_meta, mut dst_dir_meta) = if self.ino < dst.ino {
            let a = self.meta.lock();
            let b = dst.meta.lock();
            (a, b)
        } else {
            let b = dst.meta.lock();
            let a = self.meta.lock();
            (a, b)
        };
        if dst_dir_meta.raw.kind() != InodeKind::Directory {
            return Err(Errno::ENOTDIR);
        }

        let existing = dst.dir_find_locked(&mut dst_dir_meta, new)?;
        if let Some(target_ino) = existing {
            if target_ino == src_ino {
                return Ok(());
            }
            let target_inode = self.fs.load_inode(target_ino)?;
            let mut tmeta = target_inode.meta.lock();
            match (src_kind, tmeta.raw.kind()) {
                (InodeKind::Directory, InodeKind::Directory) => {
                    if !target_inode.dir_is_empty_locked(&mut tmeta)? {
                        return Err(Errno::ENOTEMPTY);
                    }
                    dst.dir_replace_locked(&mut dst_dir_meta, new, src_ino, src_kind)?;
                    self.dir_remove_locked(&mut src_dir_meta, old)?;
                    // Target dir lost its `..` link to dst, but src dir gained one -> dst nlink unchanged.
                    src_dir_meta.raw.links_count = src_dir_meta.raw.links_count.saturating_sub(1);
                    src_dir_meta.dirty = true;
                    self.fs.mark_inode_dirty(self.ino);
                    tmeta.raw.links_count = 0;
                    tmeta.dirty = true;
                    self.fs.evict_from_icache(target_ino);
                    drop(tmeta);
                    let mut smeta = src_inode.meta.lock();
                    src_inode.dir_set_dotdot_locked(&mut smeta, dst.ino)?;
                }
                (InodeKind::Directory, _) => return Err(Errno::ENOTDIR),
                (_, InodeKind::Directory) => return Err(Errno::EISDIR),
                _ => {
                    dst.dir_replace_locked(&mut dst_dir_meta, new, src_ino, src_kind)?;
                    self.dir_remove_locked(&mut src_dir_meta, old)?;
                    tmeta.raw.links_count = tmeta.raw.links_count.saturating_sub(1);
                    tmeta.dirty = true;
                    if tmeta.raw.links_count == 0 {
                        self.fs.evict_from_icache(target_ino);
                    } else {
                        self.fs.mark_inode_dirty(target_ino);
                    }
                }
            }
        } else {
            dst.dir_insert_locked(&mut dst_dir_meta, new, src_ino, src_kind)?;
            self.dir_remove_locked(&mut src_dir_meta, old)?;
            if src_kind == InodeKind::Directory {
                src_dir_meta.raw.links_count = src_dir_meta.raw.links_count.saturating_sub(1);
                src_dir_meta.dirty = true;
                self.fs.mark_inode_dirty(self.ino);
                dst_dir_meta.raw.links_count = dst_dir_meta.raw.links_count.saturating_add(1);
                dst_dir_meta.dirty = true;
                self.fs.mark_inode_dirty(dst.ino);
                let mut smeta = src_inode.meta.lock();
                src_inode.dir_set_dotdot_locked(&mut smeta, dst.ino)?;
            }
        }
        Ok(())
    }

    fn entries(&self) -> FsResult<Vec<DirEntry>> {
        let mut meta = self.meta.lock();
        if meta.raw.kind() != InodeKind::Directory {
            return Err(Errno::ENOTDIR);
        }
        let dir_blocks = meta.raw.size.div_ceil(EXT2_BLOCK_SIZE as u64);
        let mut out = Vec::new();
        for blk_idx in 0..dir_blocks {
            let phys = self.resolve_block_locked(&mut meta, blk_idx)?;
            if phys == 0 {
                continue;
            }
            let mut raw_entries: Vec<(u32, u8, String)> = Vec::new();
            self.fs.block_cache.read_block(u64::from(phys), |blk| {
                let mut off = 0usize;
                while off + 8 <= EXT2_BLOCK_SIZE {
                    let ino = read_u32(blk, off);
                    let rec_len = usize::from(read_u16(blk, off + 4));
                    let name_len = usize::from(blk[off + 6]);
                    let ft = blk[off + 7];
                    if rec_len < 8 || off + rec_len > EXT2_BLOCK_SIZE {
                        break;
                    }
                    if ino != 0 && off + 8 + name_len <= EXT2_BLOCK_SIZE {
                        if let Ok(name) = core::str::from_utf8(&blk[off + 8..off + 8 + name_len])
                            && name != "."
                            && name != ".."
                        {
                            raw_entries.push((ino, ft, name.to_string()));
                        }
                    }
                    off += rec_len;
                }
            })?;
            for (ino, ft, name) in raw_entries {
                let kind = if let Some(k) = ft_to_kind(ft) {
                    k
                } else {
                    self.fs.read_raw_inode(ino)?.kind()
                };
                out.push(DirEntry {
                    name,
                    ino: u64::from(ino),
                    kind,
                });
            }
        }
        Ok(out)
    }

    fn sync(&self, data_only: bool) -> FsResult<()> {
        if self.fs.read_only {
            return Ok(());
        }
        self.fs.flush_inode_pages(self.ino)?;
        self.flush_meta()?;
        if !data_only {
            self.fs
                .allocator
                .sync_superblock_counts(&self.fs.block_cache)?;
            self.fs.block_cache.flush_all()?;
        } else {
            // Ensure any newly allocated indirect blocks/bitmaps also hit disk.
            self.fs.block_cache.flush_all()?;
        }
        self.fs.device.flush()
    }

    fn cacheable_lookups(&self) -> bool {
        true
    }

    fn advise_readahead(&self, start_page: u64, pages: u32) -> u32 {
        let count = (pages as usize).min(32);
        if count == 0 {
            return 0;
        }
        // Resolve a contiguous run of uncached, non-hole blocks under `meta` lock.
        let (first_phys, run_pages) = {
            let mut meta = self.meta.lock();
            if meta.raw.kind() != InodeKind::File {
                return 0;
            }
            let total_pages = meta.raw.size.div_ceil(CACHE_PAGE_SIZE as u64);
            if start_page >= total_pages {
                return 0;
            }
            let limit = count.min((total_pages - start_page) as usize);
            let mut first = 0u32;
            let mut run = 0usize;
            for i in 0..limit {
                let p = start_page + i as u64;
                if self.fs.page_cache.contains(u64::from(self.ino), p) {
                    break;
                }
                let Ok(phys) = self.resolve_block_locked(&mut meta, p) else {
                    break;
                };
                if phys == 0 {
                    break;
                }
                if run == 0 {
                    first = phys;
                    run = 1;
                } else if phys == first + run as u32 {
                    run += 1;
                } else {
                    break;
                }
            }
            (first, run)
        };
        if run_pages == 0 {
            return 0;
        }
        let mut frames = Vec::with_capacity(run_pages);
        for _ in 0..run_pages {
            match CacheFrame::alloc_zeroed() {
                Ok(f) => frames.push(f),
                Err(_) => break,
            }
        }
        if frames.is_empty() {
            return 0;
        }
        let fetched = frames.len() as u32;
        let mut slices: Vec<&mut [u8]> = frames
            .iter_mut()
            .map(|f| &mut f.as_bytes_mut()[..])
            .collect();
        let dev_lba = u64::from(first_phys) * self.fs.dev_blocks_per_page;
        if self.fs.device.read_blocks_vec(dev_lba, &mut slices).is_ok() {
            for (i, frame) in frames.into_iter().enumerate() {
                self.fs.page_cache.insert_preloaded(
                    u64::from(self.ino),
                    start_page + i as u64,
                    frame,
                );
            }
            fetched
        } else {
            0
        }
    }

    fn set_times(&self, atime_ns: Option<u64>, mtime_ns: Option<u64>) -> FsResult<()> {
        self.ensure_writable()?;
        let mut meta = self.meta.lock();
        if let Some(a) = atime_ns {
            meta.raw.atime = (a / 1_000_000_000) as u32;
        }
        if let Some(m) = mtime_ns {
            meta.raw.mtime = (m / 1_000_000_000) as u32;
        }
        meta.raw.ctime = self.fs.now_secs();
        meta.dirty = true;
        self.fs.mark_inode_dirty(self.ino);
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
