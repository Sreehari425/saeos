//! Ring 3 parallel SMP userspace hammer (`usertest -- smp-stress`).
//!
//! Spawns 8 concurrent child processes via `fork()` so multiple cores execute
//! Ring 3 code, syscalls (`swapgs`), COW `#PF` handlers (`OWNED.lock()`),
//! `mmap`/`mprotect`/`munmap` shootdowns, `FXSAVE`/`FXRSTOR` migrations,
//! `FS_BASE` switches, and pipe IPC simultaneously.

use alloc::vec::Vec;
use libsaeos::descriptor::pipe;
use libsaeos::{
    ARCH_GET_FS, ARCH_SET_FS, PROT_READ, PROT_WRITE, arch_prctl, close, exit, exited_with, fork,
    getpid, mmap_anonymous, mprotect, munmap, read, wait4, write,
};

const CHILDREN: usize = 8;
const PAGE: usize = 4096;
const COW_PAGES: usize = 16;
const COW_BYTES: usize = COW_PAGES * PAGE;
const PARENT_FILL: u8 = 0xA5;
const MMAP_ROUNDS: usize = 4;

#[repr(C, align(16))]
struct TlsBlock {
    self_ptr: u64,
    tag: u64,
}

fn say(text: &[u8]) {
    write(1, text);
}

fn rdtsc() -> u64 {
    let (low, high): (u32, u32);
    unsafe { core::arch::asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack)) };
    (u64::from(high) << 32) | u64::from(low)
}

fn fs_word(offset: u64) -> u64 {
    let value: u64;
    unsafe {
        core::arch::asm!(
            "mov {out}, fs:[{off}]",
            out = out(reg) value,
            off = in(reg) offset,
            options(readonly, nostack, preserves_flags)
        );
    }
    value
}

/// Load two distinct 64-bit lanes into `xmm6` and `xmm7`, spin long enough for
/// multiple timer preemptions / CPU migrations, and verify neither register
/// changed by a single bit.
fn verify_sse_and_fs(child_id: usize, tls_block: &mut TlsBlock) -> bool {
    let mut saved_tls = 0u64;
    if arch_prctl(ARCH_GET_FS, &raw mut saved_tls as u64) != 0 {
        return false;
    }

    let tag = 0x5ae0_f000_0000_0000u64 | ((child_id as u64) << 16) | (getpid() as u64 & 0xffff);
    tls_block.self_ptr = tls_block as *const TlsBlock as u64;
    tls_block.tag = tag;
    if arch_prctl(ARCH_SET_FS, tls_block.self_ptr) != 0 {
        return false;
    }

    let lane_a: u64 = 0x1122_3344_5566_7788u64 ^ ((child_id as u64 + 1) * 0x0101_0101_0101_0101);
    let lane_b: u64 = 0x8877_6655_4433_2211u64 ^ ((getpid() as u64) * 0x1000_0001);
    let mut ok = true;

    let start = rdtsc();
    unsafe {
        core::arch::asm!(
            "movq xmm6, {a}",
            "movq xmm7, {b}",
            a = in(reg) lane_a,
            b = in(reg) lane_b,
            options(nomem, nostack, preserves_flags)
        );
    }
    while rdtsc().wrapping_sub(start) < 80_000_000 {
        let (got_a, got_b): (u64, u64);
        unsafe {
            core::arch::asm!(
                "movq {a}, xmm6",
                "movq {b}, xmm7",
                a = out(reg) got_a,
                b = out(reg) got_b,
                options(nomem, nostack, preserves_flags)
            );
        }
        if got_a != lane_a || got_b != lane_b {
            ok = false;
            break;
        }
        if fs_word(0) != tls_block.self_ptr || fs_word(8) != tag {
            ok = false;
            break;
        }
    }

    let _ = arch_prctl(ARCH_SET_FS, saved_tls);
    ok
}

fn child_main(child_id: usize, cow_base: usize, write_fd: u32) -> ! {
    // 1. Verify parent's initial COW bytes before writing.
    let cow_slice = unsafe { core::slice::from_raw_parts_mut(cow_base as *mut u8, COW_BYTES) };
    for page in 0..COW_PAGES {
        if cow_slice[page * PAGE] != PARENT_FILL || cow_slice[page * PAGE + PAGE - 1] != PARENT_FILL
        {
            exit(10);
        }
    }

    // 2. COW write storm across all 16 inherited pages (concurrent #PF across CPUs).
    let my_byte = (0x20 + child_id * 17) as u8;
    for page in 0..COW_PAGES {
        let off = page * PAGE;
        cow_slice[off] = my_byte ^ (page as u8);
        cow_slice[off + 512] = my_byte.wrapping_add(page as u8);
        cow_slice[off + PAGE - 1] = !my_byte;
    }
    for page in 0..COW_PAGES {
        let off = page * PAGE;
        if cow_slice[off] != (my_byte ^ (page as u8))
            || cow_slice[off + 512] != my_byte.wrapping_add(page as u8)
            || cow_slice[off + PAGE - 1] != !my_byte
        {
            exit(11);
        }
    }

    // 3. Concurrent mmap / write / mprotect(PROT_READ) / munmap rounds.
    for round in 0..MMAP_ROUNDS {
        let len = (4 * PAGE) as u64;
        let addr = mmap_anonymous(0, len, PROT_READ | PROT_WRITE, 0);
        if addr <= 0 {
            exit(12);
        }
        let slice = unsafe { core::slice::from_raw_parts_mut(addr as usize as *mut u8, 4 * PAGE) };
        let fill = my_byte.wrapping_add(round as u8);
        for p in 0..4 {
            slice[p * PAGE] = fill ^ (p as u8);
            slice[p * PAGE + PAGE - 1] = fill.wrapping_add(p as u8);
        }
        if mprotect(addr as u64, len, PROT_READ) != 0 {
            exit(13);
        }
        for p in 0..4 {
            if slice[p * PAGE] != (fill ^ (p as u8))
                || slice[p * PAGE + PAGE - 1] != fill.wrapping_add(p as u8)
            {
                exit(14);
            }
        }
        if munmap(addr as u64, len) != 0 {
            exit(15);
        }
    }

    // 4. Verify SSE/XMM registers and FS_BASE stay intact across preemptions.
    let mut tls = TlsBlock {
        self_ptr: 0,
        tag: 0,
    };
    if !verify_sse_and_fs(child_id, &mut tls) {
        exit(16);
    }

    // 5. Re-verify COW pages after all migrations & mmaps.
    for page in 0..COW_PAGES {
        let off = page * PAGE;
        if cow_slice[off] != (my_byte ^ (page as u8)) || cow_slice[off + PAGE - 1] != !my_byte {
            exit(17);
        }
    }

    // 6. Send checksummed completion packet back over the pipe.
    let mut msg = [0u8; 16];
    msg[0..8].copy_from_slice(&(child_id as u64).to_le_bytes());
    let checksum =
        (0x5ae0_c0de_0000_0000u64) ^ ((child_id as u64) * 0x1337_cafe) ^ (my_byte as u64);
    msg[8..16].copy_from_slice(&checksum.to_le_bytes());
    if write(write_fd, &msg) != msg.len() as i64 {
        exit(18);
    }
    let _ = close(write_fd);
    exit(0)
}

pub fn run() -> i32 {
    say(b"usertest: smp-stress starting\n");

    let cow_addr = mmap_anonymous(0, COW_BYTES as u64, PROT_READ | PROT_WRITE, 0);
    if cow_addr <= 0 {
        say(b"usertest: smp-stress FAIL: mmap cow buffer\n");
        return 1;
    }
    let cow_base = cow_addr as usize;
    let cow_slice = unsafe { core::slice::from_raw_parts_mut(cow_base as *mut u8, COW_BYTES) };
    cow_slice.fill(PARENT_FILL);

    let mut children: Vec<(i64, u32)> = Vec::with_capacity(CHILDREN);
    for child_id in 0..CHILDREN {
        let Ok([rfd, wfd]) = pipe(0) else {
            say(b"usertest: smp-stress FAIL: pipe\n");
            return 2;
        };
        let pid = fork();
        if pid < 0 {
            say(b"usertest: smp-stress FAIL: fork\n");
            return 3;
        }
        if pid == 0 {
            let _ = close(rfd);
            // Close previously opened parent read-ends so EOF works cleanly.
            for &(_, prev_rfd) in &children {
                let _ = close(prev_rfd);
            }
            child_main(child_id, cow_base, wfd);
        }
        let _ = close(wfd);
        children.push((pid, rfd));
    }

    // Collect every child's pipe checksum and exit status.
    for (child_id, &(pid, rfd)) in children.iter().enumerate() {
        let mut buf = [0u8; 16];
        let mut got = 0;
        while got < buf.len() {
            let n = read(rfd, &mut buf[got..]);
            if n <= 0 {
                break;
            }
            got += n as usize;
        }
        let _ = close(rfd);

        let mut status = 0i32;
        if wait4(pid, &mut status, 0) != pid || exited_with(status) != Some(0) {
            say(b"usertest: smp-stress FAIL: child exit status\n");
            return 4;
        }
        if got != buf.len() {
            say(b"usertest: smp-stress FAIL: short pipe read\n");
            return 5;
        }
        let got_id = u64::from_le_bytes(buf[0..8].try_into().unwrap()) as usize;
        let got_ck = u64::from_le_bytes(buf[8..16].try_into().unwrap());
        let my_byte = (0x20 + child_id * 17) as u8;
        let want_ck =
            (0x5ae0_c0de_0000_0000u64) ^ ((child_id as u64) * 0x1337_cafe) ^ (my_byte as u64);
        if got_id != child_id || got_ck != want_ck {
            say(b"usertest: smp-stress FAIL: pipe checksum mismatch\n");
            return 6;
        }
    }

    // Verify parent's own 16 pages stayed completely untouched by all 8 COW children.
    for page in 0..COW_PAGES {
        let off = page * PAGE;
        if cow_slice[off] != PARENT_FILL
            || cow_slice[off + 512] != PARENT_FILL
            || cow_slice[off + PAGE - 1] != PARENT_FILL
        {
            say(b"usertest: smp-stress FAIL: parent COW page corrupted\n");
            return 7;
        }
    }

    if munmap(cow_addr as u64, COW_BYTES as u64) != 0 {
        say(b"usertest: smp-stress FAIL: munmap cow buffer\n");
        return 8;
    }

    crate::threads::run_smp_stress();

    say(b"usertest: smp-stress PASS (children=8, cow_pages=128, threads=8, fpu=ok, fs_base=ok)\n");
    0
}
