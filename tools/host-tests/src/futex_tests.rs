use crate::futex::{FutexKey, FutexTable};
use crate::process::ProcessTable;
use crate::process::signals::{SIGHUP, SIGINT, SIGKILL, SIGWINCH, SignalAction, Signals, bit};
use crate::task::{AddressSpaceId, TaskId};

#[test]
fn futex_fifo_wake_and_partial_wake_order() {
    let mut table = FutexTable::new();
    let key = FutexKey::new(AddressSpaceId(1), 0x4000_1000);

    for tid in [10u64, 11, 12, 13] {
        let seq = table.snapshot_seq(key);
        assert!(table.try_enqueue(seq, TaskId(tid), key));
    }
    assert_eq!(table.total_waiters(), 4);

    assert_eq!(table.wake_matching(key, 0), vec![]);
    assert_eq!(table.total_waiters(), 4);

    assert_eq!(table.wake_matching(key, 2), vec![TaskId(10), TaskId(11)]);
    assert_eq!(table.total_waiters(), 2);

    assert_eq!(table.wake_matching(key, 10), vec![TaskId(12), TaskId(13)]);
    assert_eq!(table.total_waiters(), 0);
}

#[test]
fn futex_wake_seq_prevents_lost_wakeup_on_empty_bucket() {
    let mut table = FutexTable::new();
    let key = FutexKey::new(AddressSpaceId(7), 0x7fff_0000);

    // Waiter snapshots seq before reading user memory.
    let seq = table.snapshot_seq(key);
    // Concurrent waker updates user memory and calls wake while bucket is empty.
    assert_eq!(table.wake_matching(key, 1), vec![]);
    // Waiter's enqueue must fail because wake_seq advanced.
    assert!(!table.try_enqueue(seq, TaskId(42), key));
    assert_eq!(table.total_waiters(), 0);

    // Fresh snapshot succeeds.
    let seq2 = table.snapshot_seq(key);
    assert!(table.try_enqueue(seq2, TaskId(42), key));
    assert_eq!(table.total_waiters(), 1);
}

#[test]
fn futex_keys_isolate_address_spaces_and_drain_cleanly() {
    let mut table = FutexTable::new();
    let addr = 0x5000_0020;
    let k1 = FutexKey::new(AddressSpaceId(1), addr);
    let k2 = FutexKey::new(AddressSpaceId(2), addr);

    let s1 = table.snapshot_seq(k1);
    assert!(table.try_enqueue(s1, TaskId(100), k1));
    let s2 = table.snapshot_seq(k2);
    assert!(table.try_enqueue(s2, TaskId(200), k2));

    // Waking space 1 must never wake space 2 at the same virtual address.
    assert_eq!(table.wake_matching(k1, 10), vec![TaskId(100)]);
    assert_eq!(table.total_waiters(), 1);

    // Re-add waiters across multiple addresses in both spaces, then drain space 2.
    for offset in [0u64, 4, 8, 64, 4096] {
        let ka = FutexKey::new(AddressSpaceId(1), addr + offset);
        let sa = table.snapshot_seq(ka);
        assert!(table.try_enqueue(sa, TaskId(1000 + offset), ka));

        let kb = FutexKey::new(AddressSpaceId(2), addr + offset);
        let sb = table.snapshot_seq(kb);
        assert!(table.try_enqueue(sb, TaskId(2000 + offset), kb));
    }

    let drained = table.drain_space(AddressSpaceId(2));
    assert_eq!(drained.len(), 6);
    assert!(drained.contains(&TaskId(200)));
    assert_eq!(table.total_waiters(), 5);
}

#[test]
fn futex_cancel_distinguishes_timeout_from_wake() {
    let mut table = FutexTable::new();
    let key = FutexKey::new(AddressSpaceId(3), 0x1000_0004);

    let seq = table.snapshot_seq(key);
    assert!(table.try_enqueue(seq, TaskId(1), key));
    let seq = table.snapshot_seq(key);
    assert!(table.try_enqueue(seq, TaskId(2), key));

    // Task 1 is woken normally by FUTEX_WAKE.
    assert_eq!(table.wake_matching(key, 1), vec![TaskId(1)]);
    assert!(!table.cancel_waiter(key, TaskId(1)));

    // Task 2 times out while still queued.
    assert!(table.cancel_waiter(key, TaskId(2)));
    assert!(!table.cancel_waiter(key, TaskId(2)));
    assert_eq!(table.total_waiters(), 0);
}

#[test]
fn per_thread_signal_masks_and_directed_delivery() {
    let mut signals = Signals::default();
    let handler = SignalAction {
        handler: 0x40_1000,
        flags: 0,
        restorer: 0x40_2000,
        mask: bit(SIGHUP),
    };
    signals.set_action(SIGINT, handler);
    signals.set_action(SIGWINCH, handler);

    // Queue a process-wide SIGINT.
    assert!(signals.queue_process(SIGINT));

    // Thread A blocks SIGINT: must not receive it.
    let mut a_pending = 0u64;
    let a_mask = bit(SIGINT);
    assert_eq!(signals.next_pending_for(a_pending, a_mask), None);
    assert_eq!(signals.take_pending_for(&mut a_pending, a_mask), None);

    // Thread B does not block SIGINT: receives it and gets handler mask + SIGINT.
    let mut b_pending = 0u64;
    let (sig, action, new_mask) = signals
        .take_pending_for(&mut b_pending, 0)
        .expect("thread B receives SIGINT");
    assert_eq!(sig, SIGINT);
    assert_eq!(action, handler);
    assert_eq!(new_mask, bit(SIGINT) | bit(SIGHUP));

    // Thread-directed signal takes precedence over process-wide signal and
    // stays private to that thread.
    assert!(signals.queue_process(SIGINT));
    a_pending |= bit(SIGWINCH);
    let (sig, _, _) = signals
        .take_pending_for(&mut a_pending, bit(SIGINT))
        .expect("thread A receives directed SIGWINCH");
    assert_eq!(sig, SIGWINCH);
    assert_eq!(a_pending, 0);

    // SIGKILL cannot be blocked by any per-thread mask.
    assert!(signals.queue_process(SIGKILL));
    let mut c_pending = 0u64;
    let (sig, _, _) = signals
        .take_pending_for(&mut c_pending, !0u64)
        .expect("SIGKILL bypasses full mask");
    assert_eq!(sig, SIGKILL);
}

#[test]
fn process_live_thread_counter_identifies_exact_last_exiting_thread() {
    let mut table = ProcessTable::new();
    let pid = table.create(None, TaskId(1));
    table.add_thread(pid, TaskId(2)).unwrap();
    table.add_thread(pid, TaskId(3)).unwrap();

    let proc = table.process_mut(pid).unwrap();
    assert_eq!(proc.live_threads, 3);
    assert!(!proc.mark_thread_exiting());
    assert!(!proc.mark_thread_exiting());
    assert!(proc.mark_thread_exiting());
    assert_eq!(proc.live_threads, 0);
}

#[test]
fn futex_wake_skips_already_woken_waiter_and_wakes_next() {
    let mut table = FutexTable::new();
    let key = FutexKey::new(AddressSpaceId(9), 0x6000_0040);

    // Enqueue T1 (timed out / signaled, already Ready in scheduler) and T2 (still Blocked).
    let s1 = table.snapshot_seq(key);
    assert!(table.try_enqueue(s1, TaskId(1), key));
    let s2 = table.snapshot_seq(key);
    assert!(table.try_enqueue(s2, TaskId(2), key));

    let mut woken = Vec::new();
    let count = table.wake_matching_if(key, 1, |tid| {
        if tid == TaskId(1) {
            false
        } else {
            woken.push(tid);
            true
        }
    });
    assert_eq!(count, 1);
    assert_eq!(woken, vec![TaskId(2)]);
    // T1 remains queued so its own `cancel_waiter` still reports `true`
    // (preserving ETIMEDOUT / EINTR), while T2 was already popped.
    assert!(!table.cancel_waiter(key, TaskId(2)));
    assert!(table.cancel_waiter(key, TaskId(1)));
    assert_eq!(table.total_waiters(), 0);
}

#[test]
fn stale_thread_pending_signal_ignored_on_sig_ign_and_sigwinch_dfl() {
    let mut signals = Signals::default();
    let handler = SignalAction {
        handler: 0x40_1000,
        flags: 0,
        restorer: 0x40_2000,
        mask: 0,
    };
    signals.set_action(SIGINT, handler);
    signals.set_action(SIGWINCH, handler);

    // Thread received directed SIGINT and SIGWINCH while masked.
    let mut thread_pending = bit(SIGINT) | bit(SIGWINCH);

    // Disposition switches to SIG_IGN for SIGINT and SIG_DFL for SIGWINCH.
    signals.set_action(
        SIGINT,
        SignalAction {
            handler: 1,
            ..SignalAction::default()
        },
    );
    signals.set_action(SIGWINCH, SignalAction::default());

    assert_eq!(signals.next_pending_for(thread_pending, 0), None);
    assert_eq!(signals.take_pending_for(&mut thread_pending, 0), None);
    // Ignored bits are scrubbed cleanly rather than jumping to RIP=1 or killing on SIGWINCH.
    assert_eq!(thread_pending, 0);

    // Process-level termination check also ignores SIGWINCH with SIG_DFL.
    let mut table = ProcessTable::new();
    let pid = table.create(None, TaskId(1));
    let proc = table.process_mut(pid).unwrap();
    assert_eq!(proc.termination_pending_for(bit(SIGWINCH), 0), None);
}

#[test]
fn sigkill_takes_priority_over_lower_pending_signals() {
    let mut signals = Signals::default();
    signals.set_action(
        SIGINT,
        SignalAction {
            handler: 0x40_1000,
            flags: 0,
            restorer: 0x40_2000,
            mask: 0,
        },
    );
    assert!(signals.queue_process(SIGINT));
    assert!(signals.queue_process(SIGKILL));

    let mut thread_pending = bit(SIGINT);
    assert_eq!(signals.next_pending_for(thread_pending, 0), Some(SIGKILL));
    let (sig, action, _) = signals
        .take_pending_for(&mut thread_pending, 0)
        .expect("SIGKILL delivered first");
    assert_eq!(sig, SIGKILL);
    assert_eq!(action.handler, 0);
}

#[test]
fn tls_layout_handles_large_alignment_and_rejects_malformed_headers() {
    use crate::user_tls_layout::{TCB_SIZE, TlsLayout};

    // Malformed: file_size > memory_size or non-power-of-two alignment.
    assert_eq!(TlsLayout::compute(64, 32, 8), None);
    assert_eq!(TlsLayout::compute(0, 16, 6), None);
    assert_eq!(TlsLayout::compute(0, u64::MAX, 16), None);

    // Zero alignment treated as 1 (clamped up to 8).
    let small = TlsLayout::compute(16, 32, 0).expect("valid small TLS");
    let tp = small.thread_pointer_for_base(0x1000_0000).unwrap();
    assert_eq!(tp % 8, 0);
    assert!(tp - small.block_size >= 0x1000_0000);
    assert!(tp + TCB_SIZE <= 0x1000_0000 + small.total_map_size);

    // Large alignment (> 4096) with a 4096-aligned (but not 8192-aligned) base.
    let big = TlsLayout::compute(32, 128, 8192).expect("valid 8192-aligned TLS");
    let base = 0x2000_1000; // 4 KiB aligned, NOT 8 KiB aligned
    let tp = big.thread_pointer_for_base(base).expect("aligned TP fits");
    assert_eq!(tp % 8192, 0);
    assert!(tp - big.block_size >= base);
    assert!(tp + TCB_SIZE <= base + big.total_map_size);
}

#[test]
fn join_state_raw_pointer_lifecycle_under_miri() {
    use core::cell::UnsafeCell;
    use core::sync::atomic::{AtomicU32, Ordering};

    struct JoinState<T> {
        tid_futex: AtomicU32,
        result: UnsafeCell<Option<T>>,
    }

    // Mirrors `libsaeos::thread::spawn` -> `JoinHandle` move -> child write ->
    // kernel clear_child_tid -> `JoinHandle::join` reclaim under Miri.
    let state_ptr = Box::into_raw(Box::new(JoinState::<u64> {
        tid_futex: AtomicU32::new(7),
        result: UnsafeCell::new(None),
    }));
    let child_ptr: *const JoinState<u64> = state_ptr;
    let moved_handle_ptr: *mut JoinState<u64> = state_ptr;

    // Simulate child thread writing result and kernel clearing tid_futex.
    unsafe {
        *(*child_ptr).result.get() = Some(0x5ae0_1234);
        (*child_ptr).tid_futex.store(0, Ordering::Release);
    }

    // Simulate JoinHandle::join observing tid_futex == 0 and reclaiming Box.
    assert_eq!(
        unsafe { (*moved_handle_ptr).tid_futex.load(Ordering::Acquire) },
        0
    );
    let state = unsafe { Box::from_raw(moved_handle_ptr) };
    assert_eq!(state.result.into_inner(), Some(0x5ae0_1234));
}
