//! Sharded positive and negative dentry cache for fast VFS path walks.
//!
//! Caches both existing `(parent_fs_id, parent_ino, name) -> Weak<dyn Inode>`
//! and missing `(parent_fs_id, parent_ino, name) -> Negative` (`ENOENT`) entries
//! so compiler `-I` include-path storms do not linearly rescan directories.

use super::inode::Inode;
use super::lock::Mutex;
use alloc::string::{String, ToString};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

const SHARDS: usize = 64;
const MAX_PER_SHARD: usize = 128;

pub static DCACHE_POS_HITS: AtomicU64 = AtomicU64::new(0);
pub static DCACHE_NEG_HITS: AtomicU64 = AtomicU64::new(0);
pub static DCACHE_MISSES: AtomicU64 = AtomicU64::new(0);

pub enum DcacheHit {
    Positive(Arc<dyn Inode>),
    Negative,
}

enum EntryValue {
    Positive(Weak<dyn Inode>),
    Negative,
}

struct Entry {
    fs_id: u64,
    parent_ino: u64,
    name: String,
    value: EntryValue,
}

struct Shard {
    entries: Vec<Entry>,
    evict_cursor: usize,
}

impl Shard {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            evict_cursor: 0,
        }
    }
}

pub struct Dcache {
    shards: [Mutex<Shard>; SHARDS],
}

impl Dcache {
    pub const fn new() -> Self {
        Self {
            shards: [const { Mutex::new(Shard::new()) }; SHARDS],
        }
    }

    fn shard_index(fs_id: u64, parent_ino: u64, name: &str) -> usize {
        let mut h = fs_id
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .wrapping_add(parent_ino.wrapping_mul(0xbf58_476d_1ce4_e5b9));
        for &b in name.as_bytes() {
            h = h.wrapping_mul(0x1000_0000_01b3) ^ u64::from(b);
        }
        ((h >> 32) as usize ^ (h as usize)) & (SHARDS - 1)
    }

    pub fn lookup(&self, fs_id: u64, parent_ino: u64, name: &str) -> Option<DcacheHit> {
        let si = Self::shard_index(fs_id, parent_ino, name);
        let mut shard = self.shards[si].lock();
        let pos = shard
            .entries
            .iter()
            .position(|e| e.fs_id == fs_id && e.parent_ino == parent_ino && e.name == name)?;
        match &shard.entries[pos].value {
            EntryValue::Negative => {
                DCACHE_NEG_HITS.fetch_add(1, Ordering::Relaxed);
                Some(DcacheHit::Negative)
            }
            EntryValue::Positive(weak) => match weak.upgrade() {
                Some(inode) => {
                    DCACHE_POS_HITS.fetch_add(1, Ordering::Relaxed);
                    Some(DcacheHit::Positive(inode))
                }
                None => {
                    shard.entries.swap_remove(pos);
                    DCACHE_MISSES.fetch_add(1, Ordering::Relaxed);
                    None
                }
            },
        }
    }

    pub fn insert_positive(&self, fs_id: u64, parent_ino: u64, name: &str, child: &Arc<dyn Inode>) {
        self.insert(
            fs_id,
            parent_ino,
            name,
            EntryValue::Positive(Arc::downgrade(child)),
        );
    }

    pub fn insert_negative(&self, fs_id: u64, parent_ino: u64, name: &str) {
        self.insert(fs_id, parent_ino, name, EntryValue::Negative);
    }

    fn insert(&self, fs_id: u64, parent_ino: u64, name: &str, value: EntryValue) {
        let si = Self::shard_index(fs_id, parent_ino, name);
        let mut shard = self.shards[si].lock();
        if let Some(existing) = shard
            .entries
            .iter_mut()
            .find(|e| e.fs_id == fs_id && e.parent_ino == parent_ino && e.name == name)
        {
            existing.value = value;
            return;
        }
        let entry = Entry {
            fs_id,
            parent_ino,
            name: name.to_string(),
            value,
        };
        if shard.entries.len() < MAX_PER_SHARD {
            shard.entries.push(entry);
        } else {
            let idx = shard.evict_cursor % MAX_PER_SHARD;
            shard.evict_cursor = shard.evict_cursor.wrapping_add(1);
            shard.entries[idx] = entry;
        }
    }

    pub fn invalidate(&self, fs_id: u64, parent_ino: u64, name: &str) {
        let si = Self::shard_index(fs_id, parent_ino, name);
        let mut shard = self.shards[si].lock();
        if let Some(pos) = shard
            .entries
            .iter()
            .position(|e| e.fs_id == fs_id && e.parent_ino == parent_ino && e.name == name)
        {
            shard.entries.swap_remove(pos);
        }
    }

    pub fn invalidate_fs(&self, fs_id: u64) {
        for shard in &self.shards {
            let mut guard = shard.lock();
            guard.entries.retain(|e| e.fs_id != fs_id);
        }
    }
}
