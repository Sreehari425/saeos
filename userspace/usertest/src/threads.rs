//! Ring 3 preemptive multithreading tests (`thread::spawn`, `JoinHandle`,
//! TLS `errno`, SSE/XMM integrity, futex `Mutex`/`Condvar`/`Barrier`, shared-
//! `AddressSpace` `mmap`/`mprotect`/`munmap`, `FUTEX_WAIT` `EAGAIN`/`ETIMEDOUT`,
//! `tgkill` + per-thread signal masks, `exit_group`, multithreaded `fork` and
//! `execve`).

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use libsaeos::errno::{Errno, errno, set_errno};
use libsaeos::signal::{Disposition, MaskHow, SIGINT, SIGWINCH, SignalSet, mask, set_action};
use libsaeos::sync::{Barrier, Condvar, Mutex};
use libsaeos::thread;
use libsaeos::time;
use libsaeos::{
    PROT_READ, PROT_WRITE, eprintln, execve, exit, exited_with, fork, futex_wait, futex_wake,
    getpid, mmap_anonymous, mprotect, munmap, println, tgkill, wait4, write,
};

const PAGE: usize = 4096;

fn say(text: &[u8]) {
    write(1, text);
}

fn fail(code: i32, what: &[u8]) -> ! {
    say(b"usertest: threads FAIL: ");
    say(what);
    say(b"\n");
    exit(code)
}

fn rdtsc() -> u64 {
    let (low, high): (u32, u32);
    unsafe { core::arch::asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack)) };
    (u64::from(high) << 32) | u64::from(low)
}

static SIGNAL_TARGET_TID: AtomicU64 = AtomicU64::new(0);
static SIGNAL_COUNT: AtomicU32 = AtomicU32::new(0);

extern "C" fn sigwinch_handler(sig: i32) {
    if sig == SIGWINCH {
        SIGNAL_TARGET_TID.store(thread::current_tid(), Ordering::Release);
        SIGNAL_COUNT.fetch_add(1, Ordering::AcqRel);
        let _ = futex_wake(&SIGNAL_COUNT, 1);
    }
}

/// 1. Spawn 8 threads, verify shared PID, distinct TIDs, and exact join results.
fn test_spawn_join_and_ids() {
    const N: usize = 8;
    let main_pid = getpid();
    let main_tid = thread::current_tid();
    if main_tid == 0 {
        fail(160, b"main tid is 0");
    }

    let mut handles = Vec::with_capacity(N);
    for i in 0..N {
        let handle = thread::spawn(move || {
            let pid = getpid();
            let tid = thread::current_tid();
            (i, pid, tid, (i as u64) * 1000 + tid)
        })
        .unwrap_or_else(|_| fail(161, b"thread::spawn failed"));
        handles.push(handle);
    }

    let mut seen_tids = Vec::with_capacity(N + 1);
    seen_tids.push(main_tid);
    for (idx, handle) in handles.into_iter().enumerate() {
        let handle_tid = handle.tid();
        let (got_idx, pid, tid, tag) = handle.join();
        if got_idx != idx || pid != main_pid || tid != handle_tid {
            fail(162, b"pid/tid mismatch in spawned thread");
        }
        if tag != (idx as u64) * 1000 + tid {
            fail(163, b"join return value corrupted");
        }
        if seen_tids.contains(&tid) {
            fail(164, b"duplicate tid across live threads");
        }
        seen_tids.push(tid);
    }
}

/// 2. Per-thread TLS (`errno`) isolation + SSE/XMM integrity across preemptions.
fn test_tls_and_sse() {
    const N: usize = 8;
    let barrier = Arc::new(Barrier::new(N));
    set_errno(Errno(77));

    let mut handles = Vec::with_capacity(N);
    for i in 0..N {
        let b = Arc::clone(&barrier);
        let h = thread::spawn(move || {
            let my_err = Errno(200 + i as i32);
            set_errno(my_err);
            b.wait();

            let lane_a: u64 = 0x2468_ace0_1357_9bdfu64 ^ ((i as u64 + 1) * 0x0101_0101_0101_0101);
            let lane_b: u64 = 0xfedc_ba98_7654_3210u64 ^ ((i as u64 + 3) * 0x1000_0001);
            unsafe {
                core::arch::asm!(
                    "movq xmm6, {a}",
                    "movq xmm7, {b}",
                    a = in(reg) lane_a,
                    b = in(reg) lane_b,
                    options(nomem, nostack, preserves_flags)
                );
            }

            let start = rdtsc();
            for step in 0..200u32 {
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
                    return false;
                }
                if errno() != my_err {
                    return false;
                }
                if step % 25 == 0 {
                    thread::yield_now();
                }
                if rdtsc().wrapping_sub(start) > 40_000_000 && step >= 50 {
                    break;
                }
            }
            errno() == my_err
        })
        .unwrap_or_else(|_| fail(165, b"spawn tls/sse worker"));
        handles.push(h);
    }

    for h in handles {
        if !h.join() {
            fail(166, b"TLS errno or SSE XMM corrupted across threads");
        }
    }
    if errno() != Errno(77) {
        fail(167, b"main thread TLS errno overwritten by worker");
    }
    set_errno(Errno(0));
}

/// 3. Contended futex `Mutex`, `Barrier`, `Condvar`, concurrent allocator, and
///    concurrent `println!` (protected by `STDOUT` mutex).
fn test_sync_heap_and_io(iterations: usize) {
    const N: usize = 8;
    let barrier = Arc::new(Barrier::new(N));
    let counter = Arc::new(Mutex::new(0u64));
    let leader_count = Arc::new(AtomicU32::new(0));

    let mut handles = Vec::with_capacity(N);
    for i in 0..N {
        let b = Arc::clone(&barrier);
        let c = Arc::clone(&counter);
        let l = Arc::clone(&leader_count);
        let h = thread::spawn(move || {
            if b.wait() {
                l.fetch_add(1, Ordering::AcqRel);
            }
            for step in 0..iterations {
                {
                    let mut guard = c.lock();
                    *guard += 1;
                }
                // Exercise global heap allocator under real multi-core contention.
                let mut v = Vec::with_capacity(16 + (step % 32));
                v.push((i as u64) ^ (step as u64));
                v.push(step as u64);
                if v[0] != ((i as u64) ^ (step as u64)) {
                    return false;
                }
                if step == iterations / 2 && i < 4 {
                    println!("usertest: thread {} midpoint ok", i);
                }
            }
            if b.wait() {
                l.fetch_add(1, Ordering::AcqRel);
            }
            true
        })
        .unwrap_or_else(|_| fail(168, b"spawn sync worker"));
        handles.push(h);
    }

    for h in handles {
        if !h.join() {
            fail(169, b"sync/heap worker failed");
        }
    }
    if *counter.lock() != (N * iterations) as u64 {
        fail(170, b"futex Mutex lost increments");
    }
    if leader_count.load(Ordering::Acquire) != 2 {
        fail(171, b"Barrier leader count wrong across 2 generations");
    }

    // Bounded producer-consumer queue using Mutex + two Condvars.
    const PRODUCERS: usize = 4;
    const CONSUMERS: usize = 4;
    const ITEMS_PER_PRODUCER: usize = 150;
    const CAP: usize = 8;

    struct Queue {
        items: Vec<u64>,
        done_producers: usize,
    }
    let queue = Arc::new(Mutex::new(Queue {
        items: Vec::with_capacity(CAP),
        done_producers: 0,
    }));
    let not_full = Arc::new(Condvar::new());
    let not_empty = Arc::new(Condvar::new());

    let mut prod_handles = Vec::with_capacity(PRODUCERS);
    for p in 0..PRODUCERS {
        let q = Arc::clone(&queue);
        let nf = Arc::clone(&not_full);
        let ne = Arc::clone(&not_empty);
        prod_handles.push(
            thread::spawn(move || {
                let mut local_sum = 0u64;
                for k in 0..ITEMS_PER_PRODUCER {
                    let val = (p * ITEMS_PER_PRODUCER + k + 1) as u64;
                    let mut guard = q.lock();
                    while guard.items.len() >= CAP {
                        guard = nf.wait(guard);
                    }
                    guard.items.push(val);
                    ne.notify_one();
                    local_sum += val;
                }
                let mut guard = q.lock();
                guard.done_producers += 1;
                if guard.done_producers == PRODUCERS {
                    ne.notify_all();
                }
                local_sum
            })
            .unwrap_or_else(|_| fail(172, b"spawn producer")),
        );
    }

    let mut cons_handles = Vec::with_capacity(CONSUMERS);
    for _ in 0..CONSUMERS {
        let q = Arc::clone(&queue);
        let nf = Arc::clone(&not_full);
        let ne = Arc::clone(&not_empty);
        cons_handles.push(
            thread::spawn(move || {
                let mut sum = 0u64;
                loop {
                    let mut guard = q.lock();
                    while guard.items.is_empty() && guard.done_producers < PRODUCERS {
                        guard = ne.wait(guard);
                    }
                    if let Some(val) = guard.items.pop() {
                        nf.notify_one();
                        drop(guard);
                        sum += val;
                    } else if guard.done_producers == PRODUCERS {
                        break;
                    }
                }
                sum
            })
            .unwrap_or_else(|_| fail(173, b"spawn consumer")),
        );
    }

    let produced: u64 = prod_handles.into_iter().map(|h| h.join()).sum();
    let consumed: u64 = cons_handles.into_iter().map(|h| h.join()).sum();
    let total_items = (PRODUCERS * ITEMS_PER_PRODUCER) as u64;
    let expected = total_items * (total_items + 1) / 2;
    if produced != expected || consumed != expected {
        fail(174, b"Condvar producer/consumer sum mismatch");
    }
}

/// 4. Concurrent `mmap` / `mprotect` / `munmap` in the SAME `AddressSpace`
///    (stressing shared-CR3 TLB shootdowns across online CPUs).
fn test_shared_address_space_mmap(rounds: usize) {
    const N: usize = 8;
    let barrier = Arc::new(Barrier::new(N));
    let mut handles = Vec::with_capacity(N);
    for i in 0..N {
        let b = Arc::clone(&barrier);
        handles.push(
            thread::spawn(move || {
                b.wait();
                let len = (4 * PAGE) as u64;
                for round in 0..rounds {
                    let addr = mmap_anonymous(0, len, PROT_READ | PROT_WRITE, 0);
                    if addr <= 0 {
                        return false;
                    }
                    let slice = unsafe {
                        core::slice::from_raw_parts_mut(addr as usize as *mut u8, 4 * PAGE)
                    };
                    let tag = ((i * 29 + round * 7) & 0xff) as u8;
                    for p in 0..4 {
                        slice[p * PAGE] = tag ^ (p as u8);
                        slice[p * PAGE + PAGE - 1] = !tag;
                    }
                    if mprotect(addr as u64, len, PROT_READ) != 0 {
                        return false;
                    }
                    for p in 0..4 {
                        if slice[p * PAGE] != (tag ^ (p as u8))
                            || slice[p * PAGE + PAGE - 1] != !tag
                        {
                            return false;
                        }
                    }
                    if munmap(addr as u64, len) != 0 {
                        return false;
                    }
                }
                true
            })
            .unwrap_or_else(|_| fail(175, b"spawn mmap worker")),
        );
    }
    for h in handles {
        if !h.join() {
            fail(176, b"shared-AddressSpace mmap/mprotect/munmap failed");
        }
    }
}

/// 5. `FUTEX_WAIT` `EAGAIN` and `ETIMEDOUT` behavior.
fn test_futex_eagain_and_timeout() {
    let word = AtomicU32::new(123);
    // Mismatched expected value -> immediate -EAGAIN (-11).
    if futex_wait(&word, 999, None) != -11 {
        fail(177, b"FUTEX_WAIT mismatch did not return EAGAIN");
    }
    // Zero timeout with mismatch still returns -EAGAIN.
    if futex_wait(&word, 999, Some(0)) != -11 {
        fail(
            178,
            b"FUTEX_WAIT mismatch+zero-timeout did not return EAGAIN",
        );
    }
    // Matching value with 25 ms timeout -> -ETIMEDOUT (-110) after >= 15 ms.
    let before = time::now();
    let rc = futex_wait(&word, 123, Some(25 * time::NANOS_PER_MILLISECOND));
    let elapsed = time::now().saturating_sub(before);
    if rc != -110 {
        fail(179, b"FUTEX_WAIT timeout did not return ETIMEDOUT");
    }
    if elapsed < 15 * time::NANOS_PER_MILLISECOND {
        fail(180, b"FUTEX_WAIT timed out too early");
    }
}

/// 6. `tgkill` directed signal delivery and per-thread `rt_sigprocmask`.
fn test_tgkill_and_per_thread_signals() {
    SIGNAL_TARGET_TID.store(0, Ordering::Release);
    SIGNAL_COUNT.store(0, Ordering::Release);
    set_action(
        SIGWINCH,
        Disposition::Handler(sigwinch_handler),
        SignalSet::EMPTY,
    )
    .unwrap_or_else(|_| fail(181, b"set_action SIGWINCH"));

    // Main thread blocks SIGWINCH; worker does NOT (unblocks explicitly).
    let prev_mask = mask(MaskHow::Block, Some(SignalSet::EMPTY.with(SIGWINCH)))
        .unwrap_or_else(|_| fail(182, b"mask block SIGWINCH"));

    let ready = Arc::new(AtomicU32::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let r = Arc::clone(&ready);
    let d = Arc::clone(&done);

    let worker = thread::spawn(move || {
        // Verify child inherited SIGWINCH blocked, then unblock it locally.
        let inherited = mask(MaskHow::Unblock, Some(SignalSet::EMPTY.with(SIGWINCH)))
            .unwrap_or_else(|_| fail(183, b"worker mask unblock"));
        if !inherited.contains(SIGWINCH) {
            return false;
        }
        r.store(1, Ordering::Release);
        let _ = futex_wake(&r, 1);
        while !d.load(Ordering::Acquire) {
            thread::yield_now();
        }
        true
    })
    .unwrap_or_else(|_| fail(184, b"spawn tgkill worker"));

    while ready.load(Ordering::Acquire) == 0 {
        let _ = futex_wait(&ready, 0, None);
    }

    let pid = getpid();
    let wtid = worker.tid() as i64;
    // Signal 0 existence probe.
    if tgkill(pid, wtid, 0) != 0 {
        fail(185, b"tgkill signal 0 failed");
    }
    // Deliver SIGWINCH specifically to worker thread.
    if tgkill(pid, wtid, SIGWINCH) != 0 {
        fail(186, b"tgkill SIGWINCH failed");
    }
    while SIGNAL_COUNT.load(Ordering::Acquire) == 0 {
        let _ = futex_wait(&SIGNAL_COUNT, 0, Some(100 * time::NANOS_PER_MILLISECOND));
    }
    done.store(true, Ordering::Release);

    if !worker.join() {
        fail(187, b"tgkill worker mask inheritance check failed");
    }
    if SIGNAL_TARGET_TID.load(Ordering::Acquire) != wtid as u64 {
        fail(188, b"tgkill delivered signal to wrong thread");
    }

    // Restore main thread mask and SIGWINCH default disposition.
    let _ = mask(MaskHow::Set, Some(prev_mask));
    let _ = set_action(SIGWINCH, Disposition::Default, SignalSet::EMPTY);
}

/// 7. `exit_group` terminates sibling threads (both spinning and futex-parked).
fn test_exit_group_teardown() {
    let pid = fork();
    if pid < 0 {
        fail(189, b"fork for exit_group test");
    }
    if pid == 0 {
        let started = Arc::new(AtomicU32::new(0));
        let parked = Arc::new(AtomicU32::new(1));
        for i in 0..4usize {
            let s = Arc::clone(&started);
            let p = Arc::clone(&parked);
            let _detached = thread::spawn(move || {
                s.fetch_add(1, Ordering::AcqRel);
                let _ = futex_wake(&s, 1);
                if i % 2 == 0 {
                    loop {
                        let _ = futex_wait(&p, 1, None);
                    }
                } else {
                    loop {
                        core::hint::spin_loop();
                    }
                }
            })
            .unwrap_or_else(|_| exit(90));
        }
        while started.load(Ordering::Acquire) < 4 {
            let cur = started.load(Ordering::Acquire);
            if cur < 4 {
                let _ = futex_wait(&started, cur, None);
            }
        }
        // SYS_EXIT_GROUP(42): must kill all 4 siblings and exit with 42.
        exit(42);
    }
    let mut status = 0i32;
    if wait4(pid, &mut status, 0) != pid || exited_with(status) != Some(42) {
        fail(190, b"exit_group child did not exit cleanly with 42");
    }
}

/// 8. Multithreaded `fork` and multithreaded `execve`.
fn test_multithreaded_fork_and_execve() {
    // 8a. Multithreaded fork: child with 3 live sibling threads forks a
    //     single-threaded grandchild that itself spawns and joins a thread.
    let pid = fork();
    if pid < 0 {
        fail(191, b"fork for mt-fork test");
    }
    if pid == 0 {
        let started = Arc::new(AtomicU32::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let mut workers = Vec::new();
        for _ in 0..3 {
            let s = Arc::clone(&started);
            let st = Arc::clone(&stop);
            workers.push(
                thread::spawn(move || {
                    s.fetch_add(1, Ordering::AcqRel);
                    let _ = futex_wake(&s, 1);
                    while !st.load(Ordering::Acquire) {
                        thread::yield_now();
                    }
                })
                .unwrap_or_else(|_| exit(91)),
            );
        }
        while started.load(Ordering::Acquire) < 3 {
            let cur = started.load(Ordering::Acquire);
            if cur < 3 {
                let _ = futex_wait(&started, cur, None);
            }
        }
        let gpid = fork();
        if gpid < 0 {
            exit(92);
        }
        if gpid == 0 {
            let h = thread::spawn(|| 77i32).unwrap_or_else(|_| exit(93));
            exit(h.join());
        }
        let mut gstatus = 0i32;
        if wait4(gpid, &mut gstatus, 0) != gpid || exited_with(gstatus) != Some(77) {
            exit(94);
        }
        stop.store(true, Ordering::Release);
        for w in workers {
            w.join();
        }
        exit(0);
    }
    let mut status = 0i32;
    if wait4(pid, &mut status, 0) != pid || exited_with(status) != Some(0) {
        fail(192, b"multithreaded fork test failed");
    }

    // 8b. Multithreaded execve: child with 3 live sibling threads (spinning +
    //     futex-parked) calls execve("/bin/hello") -> siblings must be reaped
    //     and old AddressSpace freed cleanly without crashing.
    let pid = fork();
    if pid < 0 {
        fail(193, b"fork for mt-execve test");
    }
    if pid == 0 {
        let started = Arc::new(AtomicU32::new(0));
        let parked = Arc::new(AtomicU32::new(1));
        for i in 0..3usize {
            let s = Arc::clone(&started);
            let p = Arc::clone(&parked);
            let _detached = thread::spawn(move || {
                s.fetch_add(1, Ordering::AcqRel);
                let _ = futex_wake(&s, 1);
                if i == 0 {
                    loop {
                        let _ = futex_wait(&p, 1, None);
                    }
                } else {
                    loop {
                        core::hint::spin_loop();
                    }
                }
            })
            .unwrap_or_else(|_| exit(95));
        }
        while started.load(Ordering::Acquire) < 3 {
            let cur = started.load(Ordering::Acquire);
            if cur < 3 {
                let _ = futex_wait(&started, cur, None);
            }
        }
        // Failed execve must NOT kill siblings or corrupt the process.
        if execve(b"/no/such/binary\0", &[], &[]) != -2 {
            exit(96);
        }
        execve(b"/bin/hello\0", &[b"hello\0"], &[b"FROM=mt-exec\0"]);
        exit(97);
    }
    let mut status = 0i32;
    if wait4(pid, &mut status, 0) != pid || exited_with(status) != Some(0) {
        fail(194, b"multithreaded execve test failed");
    }
}

/// 9. Regression for Fix #1: a timed-out waiter T1 ahead of untimed waiter T2
///    must NOT consume `futex_wake(1)`'s wake budget and strand T2.
fn test_futex_wake_past_timed_out_waiter() {
    for _ in 0..8 {
        let word = Arc::new(AtomicU32::new(0));
        let t1_ready = Arc::new(AtomicU32::new(0));
        let t2_ready = Arc::new(AtomicU32::new(0));

        let w1 = Arc::clone(&word);
        let r1 = Arc::clone(&t1_ready);
        let h1 = thread::spawn(move || {
            r1.store(1, Ordering::Release);
            let _ = futex_wake(&r1, 1);
            futex_wait(&w1, 0, Some(2 * time::NANOS_PER_MILLISECOND))
        })
        .unwrap_or_else(|_| fail(195, b"spawn futex T1"));

        while t1_ready.load(Ordering::Acquire) == 0 {
            let _ = futex_wait(&t1_ready, 0, None);
        }

        let w2 = Arc::clone(&word);
        let r2 = Arc::clone(&t2_ready);
        let h2 = thread::spawn(move || {
            r2.store(1, Ordering::Release);
            let _ = futex_wake(&r2, 1);
            futex_wait(&w2, 0, None)
        })
        .unwrap_or_else(|_| fail(196, b"spawn futex T2"));

        while t2_ready.load(Ordering::Acquire) == 0 {
            let _ = futex_wait(&t2_ready, 0, None);
        }

        // Let T1 time out while T2 stays parked behind it on the same bucket.
        time::sleep(5 * time::NANOS_PER_MILLISECOND);
        word.store(1, Ordering::Release);
        let _ = futex_wake(&word, 1);

        let rc1 = h1.join();
        if rc1 == 0 {
            // T1 happened to receive the wake instead of timing out; wake T2.
            let _ = futex_wake(&word, 1);
        } else if rc1 != -110 {
            fail(197, b"futex T1 returned unexpected status");
        }
        // If T1 timed out (-110), our single `futex_wake(1)` MUST have skipped
        // T1 and woken T2 directly.
        let rc2 = h2.join();
        if rc2 != 0 && rc2 != -11 {
            fail(198, b"futex T2 returned unexpected status");
        }
    }
}

/// 10. Regression for Fix #3: pending thread-directed SIGINT / SIGWINCH
///     followed by SIG_IGN / SIG_DFL must neither jump to RIP=1 nor kill the
///     process.
fn test_sig_ign_and_sigwinch_dfl_with_pending_tgkill() {
    extern "C" fn noop_handler(_sig: i32) {}

    set_action(SIGINT, Disposition::Handler(noop_handler), SignalSet::EMPTY)
        .unwrap_or_else(|_| fail(199, b"set_action SIGINT"));
    set_action(
        SIGWINCH,
        Disposition::Handler(noop_handler),
        SignalSet::EMPTY,
    )
    .unwrap_or_else(|_| fail(200, b"set_action SIGWINCH"));

    let blocked_ready = Arc::new(AtomicU32::new(0));
    let unblock_go = Arc::new(AtomicU32::new(0));
    let br = Arc::clone(&blocked_ready);
    let ug = Arc::clone(&unblock_go);

    let worker = thread::spawn(move || {
        let both = SignalSet::EMPTY.with(SIGINT).with(SIGWINCH);
        let prev = mask(MaskHow::Block, Some(both)).unwrap_or_else(|_| exit(98));
        br.store(1, Ordering::Release);
        let _ = futex_wake(&br, 1);

        while ug.load(Ordering::Acquire) == 0 {
            let _ = futex_wait(&ug, 0, None);
        }
        // Unblock both after dispositions switched to SIG_IGN / SIG_DFL.
        let _ = mask(MaskHow::Set, Some(prev));
        thread::yield_now();
        0x5ae0u64
    })
    .unwrap_or_else(|_| fail(201, b"spawn signal-scrub worker"));

    while blocked_ready.load(Ordering::Acquire) == 0 {
        let _ = futex_wait(&blocked_ready, 0, None);
    }

    let pid = getpid();
    let wtid = worker.tid() as i64;
    if tgkill(pid, wtid, SIGINT) != 0 || tgkill(pid, wtid, SIGWINCH) != 0 {
        fail(202, b"tgkill SIGINT/SIGWINCH failed");
    }

    // Switch dispositions while signals are queued on worker's pending_signals.
    set_action(SIGINT, Disposition::Ignore, SignalSet::EMPTY)
        .unwrap_or_else(|_| fail(203, b"set_action SIGINT SIG_IGN"));
    set_action(SIGWINCH, Disposition::Default, SignalSet::EMPTY)
        .unwrap_or_else(|_| fail(204, b"set_action SIGWINCH SIG_DFL"));

    unblock_go.store(1, Ordering::Release);
    let _ = futex_wake(&unblock_go, 1);

    if worker.join() != 0x5ae0u64 {
        fail(205, b"signal-scrub worker returned wrong value");
    }
    let _ = set_action(SIGINT, Disposition::Default, SignalSet::EMPTY);
}

/// 11. Regression for Fix #8: `tgkill` must never deliver fatal `SIGKILL` to PID 1.
fn test_tgkill_pid1_rejected() {
    let tid = thread::current_tid() as i64;
    // usertest runs as PID 1; fatal SIGKILL must be rejected with -EPERM (-1).
    if getpid() == 1 && tgkill(1, tid, 9) != -1 {
        fail(206, b"tgkill(1, tid, SIGKILL) was not rejected with EPERM");
    }
}

/// 12. Regression for Fix #10: timed `futex_wait` must never return `ETIMEDOUT`
///     before the requested monotonic duration has elapsed.
fn test_futex_timeout_never_expires_early() {
    let word = AtomicU32::new(7);
    let req = 10 * time::NANOS_PER_MILLISECOND;
    for _ in 0..5 {
        let start = time::now();
        let rc = futex_wait(&word, 7, Some(req));
        let elapsed = time::now().saturating_sub(start);
        if rc != -110 {
            fail(207, b"timed futex_wait did not return ETIMEDOUT");
        }
        if elapsed < req {
            fail(208, b"timed futex_wait returned ETIMEDOUT early");
        }
    }
}

/// 13. Regression for Fix #7: calling `eprintln!` inside a `Display` formatter
///     invoked by `println!` (while `STDOUT` is locked) must not self-deadlock.
fn test_eprint_inside_println_does_not_deadlock() {
    struct ReentrantDisplay;
    impl core::fmt::Display for ReentrantDisplay {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            eprintln!("usertest: reentrant stderr ok");
            f.write_str("ok")
        }
    }
    println!("usertest: reentrant stdout {}", ReentrantDisplay);
}

/// Default Ring 3 multithreading test suite (run by `usertest`).
pub fn run() {
    say(b"usertest: threads starting\n");
    test_spawn_join_and_ids();
    test_tls_and_sse();
    test_sync_heap_and_io(400);
    test_shared_address_space_mmap(4);
    test_futex_eagain_and_timeout();
    test_futex_timeout_never_expires_early();
    test_futex_wake_past_timed_out_waiter();
    test_tgkill_and_per_thread_signals();
    test_sig_ign_and_sigwinch_dfl_with_pending_tgkill();
    test_tgkill_pid1_rejected();
    test_eprint_inside_println_does_not_deadlock();
    test_exit_group_teardown();
    test_multithreaded_fork_and_execve();
    say(b"usertest: threads PASS\n");
}

/// Heavy multi-core Ring 3 thread stress phase (run by `usertest -- smp-stress`).
pub fn run_smp_stress() {
    say(b"usertest: smp-stress threads phase starting\n");
    test_spawn_join_and_ids();
    test_tls_and_sse();
    test_sync_heap_and_io(1500);
    test_shared_address_space_mmap(12);
    test_futex_eagain_and_timeout();
    test_futex_timeout_never_expires_early();
    test_futex_wake_past_timed_out_waiter();
    test_tgkill_and_per_thread_signals();
    test_sig_ign_and_sigwinch_dfl_with_pending_tgkill();
    test_tgkill_pid1_rejected();
    test_eprint_inside_println_does_not_deadlock();
    test_exit_group_teardown();
    test_multithreaded_fork_and_execve();
    say(b"usertest: smp-stress threads phase PASS\n");
}
