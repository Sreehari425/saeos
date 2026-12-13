use crate::fs::block::{BlockDevice, CrashDisk, RamDisk};
use crate::fs::cache::{BlockCache, CACHE_PAGE_SIZE, PageCache};
use alloc::sync::Arc;
use std::thread;

#[test]
fn block_cache_coalesces_adjacent_dirty_writes() {
    let disk = Arc::new(CrashDisk::new(512, 1024).unwrap());
    let cache = BlockCache::new(disk.clone(), 128).unwrap();

    // Write 10 contiguous 4 KiB blocks in scrambled order.
    for &blk in &[5u64, 2, 8, 3, 7, 4, 6, 1, 9, 0] {
        cache
            .write_zeroed_block(blk, |buf| {
                buf.fill((blk + 1) as u8);
            })
            .unwrap();
    }

    // Before flush, zero disk writes should have occurred (write-back).
    assert_eq!(disk.stats().1, 0);

    let flushed = cache.flush_all().unwrap();
    assert_eq!(flushed, 10);
    // All 10 contiguous blocks should have coalesced into a SINGLE write_blocks_vec call!
    assert_eq!(disk.stats().1, 1);

    // Verify on raw disk.
    let mut raw = [0u8; CACHE_PAGE_SIZE];
    for blk in 0..10u64 {
        disk.read_blocks(blk * 8, &mut raw).unwrap();
        assert!(raw.iter().all(|&b| b == (blk + 1) as u8));
    }
}

#[test]
fn block_cache_clock_eviction_preserves_dirty_and_evicts_clean() {
    let disk = Arc::new(RamDisk::new(4096, 256).unwrap());
    let cache = BlockCache::new(disk.clone(), 64).unwrap();

    // Load 40 clean blocks and 10 dirty blocks.
    for blk in 0..40u64 {
        cache.read_block(blk, |_| ()).unwrap();
    }
    for blk in 40..50u64 {
        cache.write_zeroed_block(blk, |b| b[0] = blk as u8).unwrap();
    }
    assert_eq!(cache.resident_count(), 50);

    let reclaimed = cache.reclaim_clean(25);
    assert_eq!(reclaimed, 25);
    assert_eq!(cache.resident_count(), 25);

    // Dirty blocks must still be intact and flushable.
    assert_eq!(cache.flush_all().unwrap(), 10);
    let mut verify = [0u8; 4096];
    for blk in 40..50u64 {
        disk.read_block(blk, &mut verify).unwrap();
        assert_eq!(verify[0], blk as u8);
    }
}

#[test]
fn page_cache_truncate_and_multithreaded_stress() {
    let pc = Arc::new(PageCache::new(256));

    // Populate 6 pages for inode 7.
    for p in 0..6u64 {
        let page = pc.get_or_load(7, p, true, |_| Ok(())).unwrap();
        page.with_write(|b| b.fill((p + 0x10) as u8)).unwrap();
    }
    assert_eq!(pc.dirty_pages_for_inode(7).len(), 6);

    // Truncate to 2.5 pages (10240 bytes): pages 3..6 dropped, page 2 tail zeroed.
    pc.truncate(7, 2 * 4096 + 2048);
    assert_eq!(pc.dirty_pages_for_inode(7).len(), 3);
    let p2 = pc.get_or_load(7, 2, false, |_| Ok(())).unwrap();
    p2.with_read(|b| {
        assert!(b[..2048].iter().all(|&x| x == 0x12));
        assert!(b[2048..].iter().all(|&x| x == 0));
    })
    .unwrap();

    // Multi-threaded concurrent reads/writes across 4 threads.
    let mut handles = Vec::new();
    for t in 0..4u64 {
        let pc = pc.clone();
        handles.push(thread::spawn(move || {
            for iter in 0..64u64 {
                let ino = 100 + (iter % 8);
                let page_idx = (iter + t) % 4;
                let page = pc
                    .get_or_load(ino, page_idx, false, |buf| {
                        buf.fill(0xAB);
                        Ok(())
                    })
                    .unwrap();
                if iter % 3 == 0 {
                    page.with_write(|b| b[0] = (t as u8).wrapping_add(1))
                        .unwrap();
                } else {
                    page.with_read(|b| assert!(b[1] == 0xAB || b[1] == 0))
                        .unwrap();
                }
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
}
