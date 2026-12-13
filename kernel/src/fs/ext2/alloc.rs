//! High-speed per-group EXT2 block and inode bitmap allocator.
//!
//! Uses 64-bit word scanning and per-group next-free cursors + per-file goal
//! hints to keep sequential files contiguous and avoid $O(N^2)$ bitmap scans.

use super::format::{EXT2_BLOCK_SIZE, GroupDesc, Superblock, write_u32};
use crate::fs::cache::BlockCache;
use crate::fs::errno::{Errno, FsResult};
use crate::fs::lock::SleepMutex;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

struct GroupState {
    desc: GroupDesc,
    next_block_hint: u32,
    next_inode_hint: u32,
}

pub struct Allocator {
    first_data_block: u32,
    blocks_count: u32,
    inodes_count: u32,
    blocks_per_group: u32,
    inodes_per_group: u32,
    free_blocks_total: AtomicU32,
    free_inodes_total: AtomicU32,
    groups: Vec<SleepMutex<GroupState>>,
}

impl Allocator {
    pub fn new(sb: &Superblock, descs: Vec<GroupDesc>) -> Self {
        let groups = descs
            .into_iter()
            .map(|desc| {
                SleepMutex::new(GroupState {
                    desc,
                    next_block_hint: 0,
                    next_inode_hint: 0,
                })
            })
            .collect();
        Self {
            first_data_block: sb.first_data_block,
            blocks_count: sb.blocks_count,
            inodes_count: sb.inodes_count,
            blocks_per_group: sb.blocks_per_group,
            inodes_per_group: sb.inodes_per_group,
            free_blocks_total: AtomicU32::new(sb.free_blocks_count),
            free_inodes_total: AtomicU32::new(sb.free_inodes_count),
            groups,
        }
    }

    pub fn free_blocks(&self) -> u32 {
        self.free_blocks_total.load(Ordering::Relaxed)
    }

    pub fn free_inodes(&self) -> u32 {
        self.free_inodes_total.load(Ordering::Relaxed)
    }

    pub fn group_desc(&self, group: usize) -> GroupDesc {
        self.groups[group].lock().desc
    }

    fn blocks_in_group(&self, group: usize) -> u32 {
        let start = self.first_data_block + (group as u32) * self.blocks_per_group;
        self.blocks_count
            .saturating_sub(start)
            .min(self.blocks_per_group)
    }

    fn inodes_in_group(&self, group: usize) -> u32 {
        let start = (group as u32) * self.inodes_per_group;
        self.inodes_count
            .saturating_sub(start)
            .min(self.inodes_per_group)
    }

    /// Persist a single group descriptor into the BGDT in `BlockCache`.
    fn write_group_desc(cache: &BlockCache, group: usize, desc: &GroupDesc) -> FsResult<()> {
        let byte_off = group * GroupDesc::SIZE;
        let bgdt_block = 1 + (byte_off / EXT2_BLOCK_SIZE) as u64;
        let off = byte_off % EXT2_BLOCK_SIZE;
        cache.modify_block(bgdt_block, |blk| {
            desc.encode(&mut blk[off..off + GroupDesc::SIZE]);
        })
    }

    /// Update superblock free block/inode counters in `BlockCache`.
    pub fn sync_superblock_counts(&self, cache: &BlockCache) -> FsResult<()> {
        let fb = self.free_blocks_total.load(Ordering::Acquire);
        let fi = self.free_inodes_total.load(Ordering::Acquire);
        cache.modify_block(0, |blk| {
            write_u32(blk, 1024 + 12, fb);
            write_u32(blk, 1024 + 16, fi);
        })
    }

    /// Find first zero bit in `bitmap[0..limit]` starting at `start_bit`, wrapping
    /// around once. Uses 64-bit word scanning for high speed.
    fn find_zero_bit(bitmap: &[u8; EXT2_BLOCK_SIZE], limit: u32, start_bit: u32) -> Option<u32> {
        let limit = limit.min((EXT2_BLOCK_SIZE * 8) as u32);
        if limit == 0 {
            return None;
        }
        let start = start_bit % limit;
        if let Some(b) = Self::scan_range(bitmap, start, limit) {
            return Some(b);
        }
        if start > 0 {
            return Self::scan_range(bitmap, 0, start);
        }
        None
    }

    fn scan_range(bitmap: &[u8; EXT2_BLOCK_SIZE], start: u32, end: u32) -> Option<u32> {
        let mut bit = start;
        // Align to 64-bit word boundary.
        while bit < end && (bit & 63) != 0 {
            let byte = bitmap[(bit >> 3) as usize];
            if (byte & (1 << (bit & 7))) == 0 {
                return Some(bit);
            }
            bit += 1;
        }
        while bit + 64 <= end {
            let off = (bit >> 3) as usize;
            let word = u64::from_le_bytes(bitmap[off..off + 8].try_into().unwrap());
            if word != u64::MAX {
                let tz = (!word).trailing_zeros();
                return Some(bit + tz);
            }
            bit += 64;
        }
        while bit < end {
            let byte = bitmap[(bit >> 3) as usize];
            if (byte & (1 << (bit & 7))) == 0 {
                return Some(bit);
            }
            bit += 1;
        }
        None
    }

    #[inline]
    fn set_bit(bitmap: &mut [u8; EXT2_BLOCK_SIZE], bit: u32) {
        bitmap[(bit >> 3) as usize] |= 1 << (bit & 7);
    }

    #[inline]
    fn clear_bit(bitmap: &mut [u8; EXT2_BLOCK_SIZE], bit: u32) -> bool {
        let idx = (bit >> 3) as usize;
        let mask = 1u8 << (bit & 7);
        let was_set = (bitmap[idx] & mask) != 0;
        bitmap[idx] &= !mask;
        was_set
    }

    /// Allocate one 4 KiB block, preferring `goal_block` (for contiguous file
    /// layout) and falling back to other block groups.
    pub fn alloc_block(&self, cache: &BlockCache, goal_block: Option<u32>) -> FsResult<u32> {
        if self.free_blocks_total.load(Ordering::Acquire) == 0 {
            return Err(Errno::ENOSPC);
        }
        let num_groups = self.groups.len();
        let (start_group, goal_bit) = match goal_block {
            Some(gb) if gb >= self.first_data_block && gb < self.blocks_count => {
                let rel = gb - self.first_data_block;
                (
                    (rel / self.blocks_per_group) as usize % num_groups,
                    Some(rel % self.blocks_per_group),
                )
            }
            _ => (0, None),
        };

        for step in 0..num_groups {
            let g = (start_group + step) % num_groups;
            let mut state = self.groups[g].lock();
            if state.desc.free_blocks_count == 0 {
                continue;
            }
            let limit = self.blocks_in_group(g);
            let start_bit = if step == 0 {
                goal_bit.unwrap_or(state.next_block_hint)
            } else {
                state.next_block_hint
            };
            let bitmap_blk = u64::from(state.desc.block_bitmap);
            let allocated = cache.modify_block(bitmap_blk, |bm| {
                let bit = Self::find_zero_bit(bm, limit, start_bit)?;
                Self::set_bit(bm, bit);
                Some(bit)
            })?;
            if let Some(bit) = allocated {
                state.desc.free_blocks_count -= 1;
                state.next_block_hint = if bit + 1 < limit { bit + 1 } else { 0 };
                let desc_copy = state.desc;
                Self::write_group_desc(cache, g, &desc_copy)?;
                drop(state);
                self.free_blocks_total.fetch_sub(1, Ordering::AcqRel);
                let blk = self.first_data_block + (g as u32) * self.blocks_per_group + bit;
                return Ok(blk);
            }
        }
        Err(Errno::ENOSPC)
    }

    /// Free a previously allocated 4 KiB block.
    pub fn free_block(&self, cache: &BlockCache, block: u32) -> FsResult<()> {
        if block < self.first_data_block || block >= self.blocks_count {
            return Err(Errno::EINVAL);
        }
        let rel = block - self.first_data_block;
        let g = (rel / self.blocks_per_group) as usize;
        let bit = rel % self.blocks_per_group;
        let mut state = self.groups[g].lock();
        let bitmap_blk = u64::from(state.desc.block_bitmap);
        let was_set = cache.modify_block(bitmap_blk, |bm| Self::clear_bit(bm, bit))?;
        if was_set {
            state.desc.free_blocks_count += 1;
            if bit < state.next_block_hint {
                state.next_block_hint = bit;
            }
            let desc_copy = state.desc;
            Self::write_group_desc(cache, g, &desc_copy)?;
            drop(state);
            self.free_blocks_total.fetch_add(1, Ordering::AcqRel);
        }
        Ok(())
    }

    /// Allocate a free inode, preferring `parent_group`.
    pub fn alloc_inode(
        &self,
        cache: &BlockCache,
        parent_group: usize,
        is_dir: bool,
    ) -> FsResult<u32> {
        if self.free_inodes_total.load(Ordering::Acquire) == 0 {
            return Err(Errno::ENOSPC);
        }
        let num_groups = self.groups.len();
        let start_group = parent_group % num_groups;

        for step in 0..num_groups {
            let g = (start_group + step) % num_groups;
            let mut state = self.groups[g].lock();
            if state.desc.free_inodes_count == 0 {
                continue;
            }
            let limit = self.inodes_in_group(g);
            let start_bit = state.next_inode_hint;
            let bitmap_blk = u64::from(state.desc.inode_bitmap);
            let allocated = cache.modify_block(bitmap_blk, |bm| {
                let bit = Self::find_zero_bit(bm, limit, start_bit)?;
                Self::set_bit(bm, bit);
                Some(bit)
            })?;
            if let Some(bit) = allocated {
                state.desc.free_inodes_count -= 1;
                if is_dir {
                    state.desc.used_dirs_count += 1;
                }
                state.next_inode_hint = if bit + 1 < limit { bit + 1 } else { 0 };
                let desc_copy = state.desc;
                Self::write_group_desc(cache, g, &desc_copy)?;
                drop(state);
                self.free_inodes_total.fetch_sub(1, Ordering::AcqRel);
                let ino = (g as u32) * self.inodes_per_group + bit + 1;
                return Ok(ino);
            }
        }
        Err(Errno::ENOSPC)
    }

    /// Free an inode and update `bg_used_dirs_count` if `is_dir`.
    pub fn free_inode(&self, cache: &BlockCache, ino: u32, is_dir: bool) -> FsResult<()> {
        if ino == 0 || ino > self.inodes_count {
            return Err(Errno::EINVAL);
        }
        let g = ((ino - 1) / self.inodes_per_group) as usize;
        let bit = (ino - 1) % self.inodes_per_group;
        let mut state = self.groups[g].lock();
        let bitmap_blk = u64::from(state.desc.inode_bitmap);
        let was_set = cache.modify_block(bitmap_blk, |bm| Self::clear_bit(bm, bit))?;
        if was_set {
            state.desc.free_inodes_count += 1;
            if is_dir && state.desc.used_dirs_count > 0 {
                state.desc.used_dirs_count -= 1;
            }
            if bit < state.next_inode_hint {
                state.next_inode_hint = bit;
            }
            let desc_copy = state.desc;
            Self::write_group_desc(cache, g, &desc_copy)?;
            drop(state);
            self.free_inodes_total.fetch_add(1, Ordering::AcqRel);
        }
        Ok(())
    }

    pub fn inode_group(&self, ino: u32) -> usize {
        ((ino - 1) / self.inodes_per_group) as usize
    }

    pub fn inode_location(&self, ino: u32, inode_size: u16) -> FsResult<(u64, usize)> {
        if ino == 0 || ino > self.inodes_count {
            return Err(Errno::ENOENT);
        }
        let g = ((ino - 1) / self.inodes_per_group) as usize;
        let idx = ((ino - 1) % self.inodes_per_group) as usize;
        let table_start = u64::from(self.groups[g].lock().desc.inode_table);
        let byte_off = idx * usize::from(inode_size);
        let blk = table_start + (byte_off / EXT2_BLOCK_SIZE) as u64;
        let off = byte_off % EXT2_BLOCK_SIZE;
        Ok((blk, off))
    }
}
