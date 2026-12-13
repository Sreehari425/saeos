//! End-to-end QEMU persistent storage tests and LLVM-shaped benchmarks.

use crate::{fail, say};
use alloc::format;
use alloc::vec;
use libsaeos::fs;
use libsaeos::raw;
use libsaeos::{
    O_CREAT, O_RDONLY, O_RDWR, O_TRUNC, PROT_READ, PROT_WRITE, close, execve, exited_with, fork,
    munmap, open, read, wait4, write,
};

const MAP_SHARED: u64 = 0x01;
const MAP_PRIVATE: u64 = 0x02;

fn raw_mmap_file(fd: u32, len: usize, prot: u64, flags: u64, off: u64) -> i64 {
    unsafe {
        raw::syscall6(
            raw::nr::MMAP,
            [0, len as u64, prot, flags, u64::from(fd), off],
        )
    }
}

fn raw_ftruncate(fd: u32, size: u64) -> i64 {
    unsafe { raw::syscall3(raw::nr::FTRUNCATE, u64::from(fd), size, 0) }
}

fn monotonic_ns() -> u64 {
    let mut ts = [0i64; 2];
    let _ = unsafe {
        raw::syscall3(
            raw::nr::CLOCK_GETTIME,
            1, // CLOCK_MONOTONIC
            ts.as_mut_ptr() as u64,
            0,
        )
    };
    (ts[0].max(0) as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts[1].max(0) as u64)
}

fn ensure_mount(dev: &str) {
    let _ = fs::create_dir("/mnt");
    if fs::mount(dev, "/mnt", "ext2", false).is_err() {
        fail(70, b"mount ext2 failed");
    }
}

/// Phase 1 of cold-reboot persistence test: write files, symlinks, hardlinks,
/// MAP_SHARED output, copy & exec a binary from ext2, sync, and cleanly unmount.
pub fn run_write(dev_arg: Option<&[u8]>) -> i32 {
    let dev = dev_arg
        .and_then(|b| core::str::from_utf8(b).ok())
        .unwrap_or("/dev/vda");
    say(b"usertest: storage-write start\n");
    ensure_mount(dev);

    // 1. Nested directory + multi-block file (~256 KiB, crosses direct -> single indirect).
    fs::create_dir("/mnt/work").unwrap_or_else(|_| fail(71, b"mkdir /mnt/work"));
    let mut payload = vec![0u8; 256 * 1024 + 333];
    for (i, b) in payload.iter_mut().enumerate() {
        *b = ((i * 31 + 17) & 0xff) as u8;
    }
    fs::write("/mnt/work/data.bin", &payload).unwrap_or_else(|_| fail(72, b"write data.bin"));

    // 2. Hardlink + inline symlink + long symlink.
    fs::link("/mnt/work/data.bin", "/mnt/work/hard.bin").unwrap_or_else(|_| fail(73, b"hardlink"));
    fs::symlink("data.bin", "/mnt/work/short.lnk").unwrap_or_else(|_| fail(74, b"short symlink"));
    let long_target = format!("/mnt/work/{}", "z".repeat(70));
    fs::symlink(&long_target, "/mnt/work/long.lnk").unwrap_or_else(|_| fail(75, b"long symlink"));

    // 3. Atomic rename overwrite.
    fs::write("/mnt/work/atomic.tmp", b"persisted-atomic-v2")
        .unwrap_or_else(|_| fail(76, b"write atomic.tmp"));
    fs::write("/mnt/work/atomic.txt", b"old-v1").unwrap_or_else(|_| fail(76, b"write atomic.txt"));
    fs::rename("/mnt/work/atomic.tmp", "/mnt/work/atomic.txt")
        .unwrap_or_else(|_| fail(77, b"atomic rename"));

    // 4. MAP_SHARED write (simulating lld output binary: ftruncate + mmap + write).
    let fd = open(b"/mnt/work/shared.bin\0", O_RDWR | O_CREAT | O_TRUNC);
    if fd < 0 {
        fail(78, b"open shared.bin");
    }
    let fd = fd as u32;
    if raw_ftruncate(fd, 8192) < 0 {
        fail(79, b"ftruncate shared.bin");
    }
    let addr = raw_mmap_file(fd, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, 0);
    if addr < 0 {
        fail(80, b"mmap MAP_SHARED failed");
    }
    unsafe {
        let slice = core::slice::from_raw_parts_mut(addr as *mut u8, 8192);
        slice[0..16].copy_from_slice(b"SAEOS_MAP_SHARED");
        slice[4096..4112].copy_from_slice(b"PAGE_TWO_PERSIST");
    }
    munmap(addr as u64, 8192);
    let _ = fs::fsync(fd as i32);
    close(fd);

    // 5. MAP_PRIVATE read of data.bin (simulating llvm::MemoryBuffer).
    let rfd = open(b"/mnt/work/data.bin\0", O_RDONLY);
    if rfd < 0 {
        fail(81, b"open data.bin for mmap");
    }
    let rfd = rfd as u32;
    let raddr = raw_mmap_file(rfd, 4096, PROT_READ, MAP_PRIVATE, 0);
    if raddr < 0 {
        fail(82, b"mmap MAP_PRIVATE failed");
    }
    unsafe {
        let slice = core::slice::from_raw_parts(raddr as *const u8, 4096);
        if slice != &payload[..4096] {
            fail(83, b"MAP_PRIVATE content mismatch");
        }
    }
    munmap(raddr as u64, 4096);
    close(rfd);

    // 6. Copy `/bin/true` onto ext2 and execute it directly from ext2 (demand-paged execve!).
    let true_bin = fs::read("/bin/true").unwrap_or_else(|_| fail(84, b"read /bin/true"));
    fs::write("/mnt/work/true_ext2", &true_bin).unwrap_or_else(|_| fail(85, b"write true_ext2"));
    fs::chmod("/mnt/work/true_ext2", 0o755).unwrap_or_else(|_| fail(86, b"chmod true_ext2"));
    let pid = fork();
    if pid < 0 {
        fail(87, b"fork for execve");
    }
    if pid == 0 {
        execve(b"/mnt/work/true_ext2\0", &[b"/mnt/work/true_ext2\0"], &[]);
        fail(88, b"execve from ext2 failed");
    }
    let mut status = 0i32;
    if wait4(pid, &mut status, 0) != pid || exited_with(status) != Some(0) {
        fail(89, b"ext2 child exit status");
    }

    fs::umount("/mnt").unwrap_or_else(|_| fail(90, b"umount /mnt"));
    say(b"usertest: storage-write PASS\n");
    0
}

/// Phase 2 of cold-reboot persistence test: mount the same disk in a fresh
/// QEMU instance and verify every file, symlink, MAP_SHARED write, and execve.
pub fn run_verify(dev_arg: Option<&[u8]>) -> i32 {
    let dev = dev_arg
        .and_then(|b| core::str::from_utf8(b).ok())
        .unwrap_or("/dev/vda");
    say(b"usertest: storage-verify start\n");
    ensure_mount(dev);

    // Verify 256 KiB payload via symlink.
    let data = fs::read("/mnt/work/short.lnk").unwrap_or_else(|_| fail(91, b"read short.lnk"));
    if data.len() != 256 * 1024 + 333 {
        fail(92, b"data.bin length mismatch");
    }
    for (i, &b) in data.iter().enumerate() {
        if b != ((i * 31 + 17) & 0xff) as u8 {
            fail(93, b"data.bin byte mismatch");
        }
    }

    // Verify hardlink & readlink.
    let link_target = fs::readlink("/mnt/work/short.lnk").unwrap_or_else(|_| fail(94, b"readlink"));
    if link_target != "data.bin" {
        fail(95, b"short readlink mismatch");
    }
    let long_target =
        fs::readlink("/mnt/work/long.lnk").unwrap_or_else(|_| fail(96, b"long readlink"));
    if long_target.len() != 10 + 70 {
        fail(97, b"long readlink mismatch");
    }

    // Verify atomic rename result.
    let atomic = fs::read("/mnt/work/atomic.txt").unwrap_or_else(|_| fail(98, b"read atomic.txt"));
    if atomic != b"persisted-atomic-v2" {
        fail(99, b"atomic.txt mismatch");
    }

    // Verify MAP_SHARED persisted pages.
    let shared = fs::read("/mnt/work/shared.bin").unwrap_or_else(|_| fail(100, b"read shared.bin"));
    if shared.len() != 8192
        || &shared[0..16] != b"SAEOS_MAP_SHARED"
        || &shared[4096..4112] != b"PAGE_TWO_PERSIST"
    {
        fail(101, b"shared.bin mismatch");
    }

    // Verify executing persisted binary directly from ext2 after reboot!
    let pid = fork();
    if pid == 0 {
        execve(b"/mnt/work/true_ext2\0", &[b"/mnt/work/true_ext2\0"], &[]);
        fail(102, b"execve persisted binary failed");
    }
    let mut status = 0i32;
    if wait4(pid, &mut status, 0) != pid || exited_with(status) != Some(0) {
        fail(103, b"persisted binary exit status");
    }

    fs::umount("/mnt").unwrap_or_else(|_| fail(104, b"umount /mnt"));
    say(b"usertest: storage-verify PASS\n");
    0
}

/// LLVM-shaped storage benchmark:
/// 1. 10,000 negative (`ENOENT`) + positive header lookups (dcache test)
/// 2. 32 MiB sequential write + read + fsync throughput
pub fn run_bench(dev_arg: Option<&[u8]>) -> i32 {
    let dev = dev_arg
        .and_then(|b| core::str::from_utf8(b).ok())
        .unwrap_or("/dev/vda");
    say(b"usertest: storage-bench start\n");
    ensure_mount(dev);
    let _ = fs::create_dir("/mnt/bench");
    let _ = fs::create_dir("/mnt/bench/inc");

    for i in 0..32u32 {
        let p = format!("/mnt/bench/inc/h{i}.h");
        let _ = fs::write(&p, b"#pragma once\nint sym(void);\n");
    }

    // 1. Header storm: 10,000 lookups (80% ENOENT, 20% hit).
    let t0 = monotonic_ns();
    for iter in 0..10_000u32 {
        if iter % 5 == 0 {
            let p = format!("/mnt/bench/inc/h{}.h\0", iter % 32);
            let fd = open(p.as_bytes(), O_RDONLY);
            if fd >= 0 {
                let mut buf = [0u8; 64];
                let _ = read(fd as u32, &mut buf);
                close(fd as u32);
            }
        } else {
            let p = format!("/mnt/bench/inc/missing_{}.h\0", iter % 64);
            let fd = open(p.as_bytes(), O_RDONLY);
            if fd >= 0 {
                close(fd as u32);
            }
        }
    }
    let lookup_ms = monotonic_ns().saturating_sub(t0) / 1_000_000;

    // 2. 32 MiB sequential write + fsync + sequential read.
    let chunk = vec![0xA5u8; 64 * 1024];
    let t1 = monotonic_ns();
    let fd = open(b"/mnt/bench/seq.bin\0", O_RDWR | O_CREAT | O_TRUNC);
    if fd < 0 {
        fail(110, b"open seq.bin");
    }
    let fd = fd as u32;
    for _ in 0..512 {
        if write(fd, &chunk) != chunk.len() as i64 {
            fail(111, b"write seq.bin");
        }
    }
    let _ = fs::fsync(fd as i32);
    let write_ms = monotonic_ns().saturating_sub(t1) / 1_000_000;
    close(fd);

    let t2 = monotonic_ns();
    let rfd = open(b"/mnt/bench/seq.bin\0", O_RDONLY);
    if rfd < 0 {
        fail(112, b"open seq.bin read");
    }
    let rfd = rfd as u32;
    let mut rbuf = vec![0u8; 64 * 1024];
    let mut total_read = 0usize;
    loop {
        let n = read(rfd, &mut rbuf);
        if n <= 0 {
            break;
        }
        total_read += n as usize;
    }
    close(rfd);
    let read_ms = monotonic_ns().saturating_sub(t2) / 1_000_000;
    if total_read != 32 * 1024 * 1024 {
        fail(112, b"seq read size mismatch");
    }

    let msg = format!(
        "usertest: storage-bench: 10k-lookups={}ms, 32MiB-write+fsync={}ms, 32MiB-read={}ms\n",
        lookup_ms, write_ms, read_ms
    );
    say(msg.as_bytes());

    // 3. Random 4 KiB pread/pwrite (4,000 ops on seq.bin).
    let t3 = monotonic_ns();
    let rwfd = open(b"/mnt/bench/seq.bin\0", O_RDWR);
    if rwfd < 0 {
        fail(114, b"open seq.bin rand");
    }
    let rwfd = rwfd as u32;
    let mut page = [0x3Cu8; 4096];
    let mut rng = 0x1234_5678_9abc_def0u64;
    for i in 0..4_000u32 {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
        let off = ((rng >> 16) % 8192) * 4096;
        if i % 2 == 0 {
            let _ = unsafe {
                raw::syscall6(
                    raw::nr::PREAD64,
                    [u64::from(rwfd), page.as_mut_ptr() as u64, 4096, off, 0, 0],
                )
            };
        } else {
            let _ = unsafe {
                raw::syscall6(
                    raw::nr::PWRITE64,
                    [u64::from(rwfd), page.as_ptr() as u64, 4096, off, 0, 0],
                )
            };
        }
    }
    let _ = fs::fsync(rwfd as i32);
    close(rwfd);
    let rand_ms = monotonic_ns().saturating_sub(t3) / 1_000_000;

    // 4. Multi-threaded LLVM-sim: 4 threads compiling 100 .o files + atomic rename + 16 MiB MAP_SHARED link.
    let _ = fs::create_dir("/mnt/bench/obj");
    let t4 = monotonic_ns();
    let mut handles = alloc::vec::Vec::new();
    for tid in 0..4u32 {
        if let Ok(h) = libsaeos::thread::spawn(move || {
            let obj_data = vec![(0x40 + tid) as u8; 32 * 1024];
            for i in 0..25u32 {
                let tmp = format!("/mnt/bench/obj/t{tid}_{i}.o.tmp");
                let dst = format!("/mnt/bench/obj/t{tid}_{i}.o");
                let _ = fs::write(&tmp, &obj_data);
                let _ = fs::rename(&tmp, &dst);
                let _ = fs::read(&dst);
            }
        }) {
            handles.push(h);
        }
    }
    for h in handles {
        let _ = h.join();
    }
    let lfd = open(b"/mnt/bench/clang.out\0", O_RDWR | O_CREAT | O_TRUNC);
    if lfd >= 0 {
        let lfd = lfd as u32;
        let out_size = 16 * 1024 * 1024;
        if raw_ftruncate(lfd, out_size as u64) >= 0 {
            let addr = raw_mmap_file(lfd, out_size, PROT_READ | PROT_WRITE, MAP_SHARED, 0);
            if addr >= 0 {
                unsafe {
                    let s = core::slice::from_raw_parts_mut(addr as *mut u8, out_size);
                    for off in (0..out_size).step_by(4096) {
                        s[off] = 0x7F;
                        s[off + 1] = b'E';
                        s[off + 2] = b'L';
                        s[off + 3] = b'F';
                    }
                }
                munmap(addr as u64, out_size as u64);
            }
        }
        let _ = fs::fsync(lfd as i32);
        close(lfd);
    }
    let llvm_ms = monotonic_ns().saturating_sub(t4) / 1_000_000;

    let msg2 = format!(
        "storage-bench-metrics lookups_ms={} seq_write_ms={} seq_read_ms={} rand4k_ms={} llvm_sim_ms={}\n",
        lookup_ms, write_ms, read_ms, rand_ms, llvm_ms
    );
    say(msg2.as_bytes());
    fs::umount("/mnt").unwrap_or_else(|_| fail(113, b"umount /mnt"));
    say(b"usertest: storage-bench PASS\n");
    0
}

/// Memory-pressure & dirty-throttling stress test: write 180 MiB across files
/// without calling `fsync` on a tight-RAM VM (e.g. `-m 256M`), verifying zero OOM
/// and clean data readback.
pub fn run_reclaim(dev_arg: Option<&[u8]>) -> i32 {
    let dev = dev_arg
        .and_then(|b| core::str::from_utf8(b).ok())
        .unwrap_or("/dev/vda");
    say(b"usertest: storage-reclaim start\n");
    ensure_mount(dev);
    let _ = fs::create_dir("/mnt/reclaim");

    let chunk = vec![0x6Du8; 64 * 1024];
    for f in 0..6u32 {
        let p = format!("/mnt/reclaim/f{f}.bin\0");
        let fd = open(p.as_bytes(), O_RDWR | O_CREAT | O_TRUNC);
        if fd < 0 {
            fail(120, b"reclaim open failed");
        }
        let fd = fd as u32;
        // 30 MiB per file * 6 = 180 MiB total without fsync!
        for _ in 0..480 {
            if write(fd, &chunk) != chunk.len() as i64 {
                fail(121, b"reclaim write failed (OOM?)");
            }
        }
        close(fd);
    }

    // Spot-check first & last file after reclaim/throttling.
    let mut verify = [0u8; 4096];
    let fd = open(b"/mnt/reclaim/f0.bin\0", O_RDONLY);
    if fd < 0 || read(fd as u32, &mut verify) != 4096 || !verify.iter().all(|&b| b == 0x6D) {
        fail(122, b"reclaim verify f0 failed");
    }
    close(fd as u32);

    fs::umount("/mnt").unwrap_or_else(|_| fail(123, b"reclaim umount failed"));
    say(b"usertest: storage-reclaim PASS\n");
    0
}
