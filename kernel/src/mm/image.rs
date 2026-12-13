//! Demand-backed executable pages and their reclaimable frame cache.

use super::{PhysAddr, PhysFrame, frame, paging::phys_to_virt};
use crate::exec::elf::{LoadPlan, PAGE_SIZE};
use crate::fs::{Errno, Inode, ext2::Ext2Inode, ramfs::FileSnapshot};
use crate::perf;
use crate::sync::IrqSpinMutex;
use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::Ordering::Relaxed;

const MAX_FRAMES: usize = (128 * 1024 * 1024) / PAGE_SIZE as usize;
const WAYS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    generation: u64,
    page: u64,
    first: u16,
    end: u16,
}

struct Entry {
    key: Key,
    frame: PhysFrame,
    referenced: bool,
}

impl Entry {
    fn retain(&mut self) -> Option<PhysFrame> {
        frame::frame_get(self.frame).ok()?;
        self.referenced = true;
        Some(self.frame)
    }
}

struct Set {
    entries: [Option<Entry>; WAYS],
    hand: usize,
}

impl Set {
    const fn empty() -> Self {
        Self {
            entries: [const { None }; WAYS],
            hand: 0,
        }
    }

    fn find(&mut self, key: Key) -> Option<&mut Entry> {
        self.entries
            .iter_mut()
            .flatten()
            .find(|entry| entry.key == key)
    }

    fn insert(&mut self, entry: Entry) -> Option<PhysFrame> {
        if let Some(slot) = self.entries.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(entry);
            perf::RESIDENT.fetch_add(1, Relaxed);
            return None;
        }
        loop {
            let slot = &mut self.entries[self.hand];
            self.hand = (self.hand + 1) % WAYS;
            let existing = slot.as_mut().expect("full cache set");
            if !core::mem::replace(&mut existing.referenced, false) {
                perf::EVICTIONS.add(1);
                return slot.replace(entry).map(|replaced| replaced.frame);
            }
        }
    }
}

struct Cache {
    sets: Vec<Set>,
    reclaim_hand: usize,
}

impl Cache {
    const fn empty() -> Self {
        Self {
            sets: Vec::new(),
            reclaim_hand: 0,
        }
    }

    fn set(&mut self, key: Key) -> Option<&mut Set> {
        if self.sets.is_empty() {
            return None;
        }
        // Spread generations across sets while keeping neighboring pages
        // of each image in distinct sets.
        let generation_hash = key.generation.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let index = ((generation_hash >> 32) + key.page / PAGE_SIZE) % self.sets.len() as u64;
        Some(&mut self.sets[index as usize])
    }

    fn victim(&mut self) -> Option<PhysFrame> {
        let capacity = self.sets.len() * WAYS;
        for _ in 0..2 * capacity {
            let index = self.reclaim_hand;
            self.reclaim_hand = (index + 1) % capacity;
            let slot = &mut self.sets[index / WAYS].entries[index % WAYS];
            let Some(entry) = slot else { continue };
            // An entry still in use by a page table will not free a frame.
            if frame::frame_refcount(entry.frame) == Some(1)
                && !core::mem::replace(&mut entry.referenced, false)
            {
                perf::RESIDENT.fetch_sub(1, Relaxed);
                perf::EVICTIONS.add(1);
                return slot.take().map(|entry| entry.frame);
            }
        }
        None
    }
}

// Faults may enter with address-space state locked. Only lock-free frame
// count operations run under CACHE; allocations and releases occur outside it.
static CACHE: IrqSpinMutex<Cache> = IrqSpinMutex::new(Cache::empty());

pub(crate) fn init(usable_frames: u64) {
    let set_count = (usable_frames / 8).min(MAX_FRAMES as u64) as usize / WAYS;
    let mut sets = Vec::new();
    if sets.try_reserve_exact(set_count).is_ok() {
        sets.resize_with(set_count, Set::empty);
        let mut cache = CACHE.lock();
        if cache.sets.is_empty() {
            cache.sets = sets;
        }
    }
}

/// Reclaim an unshared cached frame under memory pressure.
pub(crate) fn reclaim() -> bool {
    let victim = CACHE.try_lock().and_then(|mut cache| cache.victim());
    if let Some(victim) = victim {
        frame::free_frame(victim);
    }
    victim.is_some()
}

/// The source has no remaining image owners. Remove all entries for it
/// without retaining a reference to the source or its RAMFS charge.
pub(crate) fn invalidate(generation: u64) {
    const BATCH: usize = 16;
    let mut next = 0;
    loop {
        let mut cache = CACHE.lock();
        let capacity = cache.sets.len() * WAYS;
        let mut frames = [PhysFrame(0); BATCH];
        let mut count = 0;
        while next < capacity && count < BATCH {
            let slot = &mut cache.sets[next / WAYS].entries[next % WAYS];
            next += 1;
            if slot
                .as_ref()
                .is_some_and(|entry| entry.key.generation == generation)
            {
                frames[count] = slot.take().expect("matching cache entry").frame;
                count += 1;
            }
        }
        if count != 0 {
            perf::RESIDENT.fetch_sub(count as u64, Relaxed);
        }
        drop(cache);
        for frame in frames.into_iter().take(count) {
            frame::free_frame(frame);
        }
        if next == capacity {
            break;
        }
    }
}

pub enum ImageSource {
    RamSnapshot(Arc<FileSnapshot>),
    Inode(Arc<dyn Inode>),
}

pub struct Image {
    pub source: ImageSource,
    /// The ELF load plan (or single-segment mmap plan) validated against this source.
    pub plan: LoadPlan,
    /// True for `MAP_SHARED` file mappings (writable pages map directly to the
    /// shared page-cache frame rather than copy-on-write).
    pub shared: bool,
}

impl Image {
    /// Return one owned frame reference for an aligned image address. The
    /// flag indicates that a writable mapping must use copy-on-write.
    pub fn page(&self, address: u64) -> Result<(PhysFrame, bool), Errno> {
        if !address.is_multiple_of(PAGE_SIZE) {
            return Err(Errno::EFAULT);
        }
        let segment = self
            .plan
            .segments
            .iter()
            .find(|segment| (segment.start..segment.end).contains(&address))
            .ok_or(Errno::EFAULT)?;
        if segment.file_size == 0 || address >= segment.vaddr + segment.file_size {
            let frame = frame::alloc_frame_zeroed().ok_or(Errno::ENOMEM)?;
            perf::EXEC_FRAMES.add(1);
            return Ok((frame, false));
        }

        let file_page = (segment.file_offset & !(PAGE_SIZE - 1)) + (address - segment.start);
        let first = segment.vaddr.saturating_sub(address) as usize;
        let end = (segment.vaddr + segment.file_size - address).min(PAGE_SIZE) as usize;

        match &self.source {
            ImageSource::RamSnapshot(snapshot) => {
                let key = Key {
                    generation: snapshot.id(),
                    page: file_page,
                    first: first as u16,
                    end: end as u16,
                };
                if let Some(frame) = CACHE
                    .lock()
                    .set(key)
                    .and_then(|set| set.find(key)?.retain())
                {
                    perf::HITS.add(1);
                    return Ok((frame, !self.shared));
                }
                perf::MISSES.add(1);
                let frame = frame::alloc_frame_zeroed().ok_or(Errno::ENOMEM)?;
                perf::EXEC_FRAMES.add(1);
                let page = unsafe { &mut *(phys_to_virt(PhysAddr(frame.0)).0 as *mut [u8; 4096]) };
                let copied = segment.copy_file_bytes(snapshot.bytes(), address, page);
                perf::EXEC_BYTES.add(copied as u64);
                Ok(self.publish(snapshot, key, frame))
            }
            ImageSource::Inode(inode) => {
                // Unified PageCache fast path for full aligned pages on EXT2:
                // share the PageCache's own PhysFrame directly (zero double-buffering).
                if first == 0
                    && (end == PAGE_SIZE as usize || self.shared)
                    && let Some(ext2) = inode.as_any().downcast_ref::<Ext2Inode>()
                {
                    let page_idx = file_page / PAGE_SIZE;
                    let cached_page = if self.shared && segment.flags.write {
                        ext2.get_page_writable(page_idx)?
                    } else {
                        ext2.get_page(page_idx)?
                    };
                    if let Some(frame) = cached_page.retain_phys_frame() {
                        perf::HITS.add(1);
                        return Ok((frame, !self.shared));
                    }
                }
                // Partial edge page (e.g. `.data`/`.bss` boundary) or non-ext2 inode:
                // populate a private frame via `read_at`.
                let frame = frame::alloc_frame_zeroed().ok_or(Errno::ENOMEM)?;
                perf::EXEC_FRAMES.add(1);
                let page = unsafe { &mut *(phys_to_virt(PhysAddr(frame.0)).0 as *mut [u8; 4096]) };
                let mut filled = 0usize;
                let want = end.saturating_sub(first);
                let read_off = file_page + first as u64;
                while filled < want {
                    match inode.read_at(read_off + filled as u64, &mut page[first + filled..end])? {
                        0 => break,
                        n => filled += n,
                    }
                }
                perf::EXEC_BYTES.add(filled as u64);
                Ok((frame, false))
            }
        }
    }

    fn publish(
        &self,
        snapshot: &Arc<FileSnapshot>,
        key: Key,
        frame: PhysFrame,
    ) -> (PhysFrame, bool) {
        let mut cache = CACHE.lock();
        let Some(set) = cache.set(key) else {
            return (frame, false);
        };
        if let Some(entry) = set.find(key) {
            if let Some(shared) = entry.retain() {
                drop(cache);
                frame::free_frame(frame);
                return (shared, !self.shared);
            }
            return (frame, false);
        }
        if frame::frame_get(frame).is_err() {
            return (frame, false);
        }
        let victim = set.insert(Entry {
            key,
            frame,
            referenced: true,
        });
        snapshot.mark_cached();
        drop(cache);
        if let Some(victim) = victim {
            frame::free_frame(victim);
        }
        (frame, !self.shared)
    }
}

#[cfg(feature = "boot-test")]
pub(crate) fn cache_test() -> bool {
    use crate::exec::elf::{Segment, SegmentFlags};
    use crate::fs::{
        FileSystem, InodeKind,
        credentials::Permissions,
        ramfs::{RamFile, RamFs},
    };

    let stride = CACHE.lock().sets.len() as u64 * PAGE_SIZE;
    if stride == 0 {
        return false;
    }
    let filesystem = RamFs::new();
    let root = filesystem.root();
    let Ok(inode) = root.create("image", InodeKind::File, Permissions::root(0o755)) else {
        return false;
    };
    if inode.write_at(0, &[b'x'; WAYS + 1]) != Ok(WAYS + 1) {
        return false;
    }
    let file = inode
        .as_any()
        .downcast_ref::<RamFile>()
        .expect("ramfs file");
    let source = file.snapshot();
    let generation = source.id();
    let base = 0x400000;
    let image = Image {
        source: ImageSource::RamSnapshot(source),
        shared: false,
        plan: LoadPlan {
            entry: base,
            phdr_vaddr: 0,
            phnum: 0,
            segments: (0..=WAYS)
                .map(|index| {
                    let vaddr = base + index as u64 * stride;
                    Segment {
                        start: vaddr,
                        end: vaddr + PAGE_SIZE,
                        flags: SegmentFlags {
                            read: true,
                            write: true,
                            execute: false,
                        },
                        vaddr,
                        file_offset: 0,
                        file_size: 1 + index as u64,
                        mem_size: PAGE_SIZE,
                    }
                })
                .collect(),
        },
    };

    let Ok((first, cached)) = image.page(base) else {
        return false;
    };
    let mut passed = cached && frame::frame_refcount(first) == Some(2);
    // Different partial-page lengths alias one cache set. Keep the first mapping referenced while
    // filling the set and forcing its cache entry out.
    for index in 1..=WAYS {
        match image.page(base + index as u64 * stride) {
            Ok((frame, shared)) => {
                passed &= shared;
                frame::free_frame(frame);
            }
            Err(_) => passed = false,
        }
    }
    let first_key = Key {
        generation,
        page: 0,
        first: 0,
        end: 1,
    };
    let first_evicted = CACHE
        .lock()
        .set(first_key)
        .is_some_and(|set| set.find(first_key).is_none());
    let first_byte = unsafe { *(phys_to_virt(PhysAddr(first.0)).0 as *const u8) };
    passed &= first_evicted && frame::frame_refcount(first) == Some(1) && first_byte == b'x';
    frame::free_frame(first);
    passed &= reclaim();

    drop(image);
    // The inode is the only owner now. An in-place edit must discard the
    // obsolete generation's cache references even though the inode survives.
    passed &= inode.write_at(0, b"y") == Ok(1);
    passed &= file.snapshot().id() != generation;
    let obsolete = CACHE.lock().sets.iter().any(|set| {
        set.entries
            .iter()
            .flatten()
            .any(|entry| entry.key.generation == generation)
    });
    passed && !obsolete
}
