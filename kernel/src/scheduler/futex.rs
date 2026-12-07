//! Race-free hashed futex wait/wake table.
//!
//! Each of the 64 buckets has its own `IrqSpinMutex<FutexBucket>` and a
//! monotonic `wake_seq` counter. `futex::wait` snapshots `wake_seq`, releases
//! the bucket lock, reads `*uaddr` via `copy_from_user` with interrupts
//! enabled and zero locks held (preventing `#PF`-under-spinlock deadlocks),
//! and only enqueues + parks if `wake_seq` is unchanged.
//!
//! Lock order: `FutexBucket` -> `SCHEDULER` -> `PROCESSES`.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use crate::task::{AddressSpaceId, TaskId};

/// Number of hash buckets in the futex table (power of two).
pub const FUTEX_BUCKET_COUNT: usize = 64;

/// Private futex key scoped to an address space and aligned user virtual address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FutexKey {
    pub space: AddressSpaceId,
    pub addr: u64,
}

impl FutexKey {
    pub const fn new(space: AddressSpaceId, addr: u64) -> Self {
        Self { space, addr }
    }

    pub const fn bucket_index(self) -> usize {
        let mixed = (self.addr >> 2).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ self.space.0.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        ((mixed ^ (mixed >> 32)) as usize) & (FUTEX_BUCKET_COUNT - 1)
    }
}

/// A single task parked on a `FutexKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FutexWaiter {
    pub task: TaskId,
    pub key: FutexKey,
}

/// Pure single-bucket futex waiter queue with lost-wakeup sequence guard.
#[derive(Debug)]
pub struct FutexBucket {
    waiters: VecDeque<FutexWaiter>,
    wake_seq: u64,
}

impl Default for FutexBucket {
    fn default() -> Self {
        Self::new()
    }
}

impl FutexBucket {
    pub const fn new() -> Self {
        Self {
            waiters: VecDeque::new(),
            wake_seq: 0,
        }
    }

    pub const fn wake_seq(&self) -> u64 {
        self.wake_seq
    }

    pub fn len(&self) -> usize {
        self.waiters.len()
    }

    pub fn is_empty(&self) -> bool {
        self.waiters.is_empty()
    }

    /// Enqueue `task` on `key` only if `wake_seq` still matches `expected_seq`.
    /// Returns `false` if a wake raced since the caller's snapshot, meaning the
    /// caller must re-read `*uaddr` before parking.
    pub fn try_enqueue(&mut self, expected_seq: u64, task: TaskId, key: FutexKey) -> bool {
        if self.wake_seq != expected_seq {
            return false;
        }
        if !self.waiters.iter().any(|waiter| waiter.task == task) {
            self.waiters.push_back(FutexWaiter { task, key });
        }
        true
    }

    /// Wake up to `max_wake` FIFO waiters matching `key` for which `try_wake`
    /// returns `true`.
    ///
    /// Waiters for which `try_wake` returns `false` (e.g. already made `Ready`
    /// by a timer expiry or signal and awaiting their own `cancel_waiter`) are
    /// left in place so they preserve `ETIMEDOUT`/`EINTR` and do not consume
    /// wake budget that belongs to a genuinely parked waiter behind them.
    ///
    /// Always increments `wake_seq` when `max_wake > 0` (even when `waiters` is
    /// empty) so a concurrent waiter that read the old value cannot park after
    /// this wake has already fired.
    pub fn wake_matching_if(
        &mut self,
        key: FutexKey,
        max_wake: usize,
        mut try_wake: impl FnMut(TaskId) -> bool,
    ) -> usize {
        if max_wake == 0 {
            return 0;
        }
        self.wake_seq = self.wake_seq.wrapping_add(1);
        if self.waiters.is_empty() {
            return 0;
        }
        let mut woken = 0usize;
        let mut index = 0usize;
        while index < self.waiters.len() && woken < max_wake {
            if self.waiters[index].key == key && try_wake(self.waiters[index].task) {
                self.waiters.remove(index);
                woken += 1;
            } else {
                index += 1;
            }
        }
        woken
    }

    /// Pop up to `max_wake` FIFO waiters matching `key`.
    pub fn wake_matching(&mut self, key: FutexKey, max_wake: usize) -> Vec<TaskId> {
        let mut woken = Vec::new();
        self.wake_matching_if(key, max_wake, |task| {
            woken.push(task);
            true
        });
        woken
    }

    /// Remove `task` if it is still queued (e.g. after timeout or signal).
    /// Returns `true` if `task` was still present and cancelled, or `false` if
    /// it had already been removed by `wake_matching_if` / `drain_space`.
    pub fn cancel_waiter(&mut self, task: TaskId) -> bool {
        if let Some(index) = self.waiters.iter().position(|waiter| waiter.task == task) {
            self.waiters.remove(index);
            true
        } else {
            false
        }
    }

    /// Drain every waiter belonging to `space` (used when tearing down a
    /// process or switching address space in `execve`).
    pub fn drain_space(&mut self, space: AddressSpaceId) -> Vec<TaskId> {
        self.wake_seq = self.wake_seq.wrapping_add(1);
        if self.waiters.is_empty() {
            return Vec::new();
        }
        let mut woken = Vec::new();
        let mut index = 0;
        while index < self.waiters.len() {
            if self.waiters[index].key.space == space {
                if let Some(waiter) = self.waiters.remove(index) {
                    woken.push(waiter.task);
                }
            } else {
                index += 1;
            }
        }
        woken
    }
}

/// Pure 64-bucket table used directly by host and Miri tests.
#[derive(Debug)]
pub struct FutexTable {
    buckets: [FutexBucket; FUTEX_BUCKET_COUNT],
}

impl Default for FutexTable {
    fn default() -> Self {
        Self::new()
    }
}

impl FutexTable {
    pub const fn new() -> Self {
        Self {
            buckets: [const { FutexBucket::new() }; FUTEX_BUCKET_COUNT],
        }
    }

    pub fn snapshot_seq(&self, key: FutexKey) -> u64 {
        self.buckets[key.bucket_index()].wake_seq()
    }

    pub fn try_enqueue(&mut self, expected_seq: u64, task: TaskId, key: FutexKey) -> bool {
        self.buckets[key.bucket_index()].try_enqueue(expected_seq, task, key)
    }

    pub fn wake_matching_if(
        &mut self,
        key: FutexKey,
        max_wake: usize,
        try_wake: impl FnMut(TaskId) -> bool,
    ) -> usize {
        self.buckets[key.bucket_index()].wake_matching_if(key, max_wake, try_wake)
    }

    pub fn wake_matching(&mut self, key: FutexKey, max_wake: usize) -> Vec<TaskId> {
        self.buckets[key.bucket_index()].wake_matching(key, max_wake)
    }

    pub fn cancel_waiter(&mut self, key: FutexKey, task: TaskId) -> bool {
        self.buckets[key.bucket_index()].cancel_waiter(task)
    }

    pub fn drain_space(&mut self, space: AddressSpaceId) -> Vec<TaskId> {
        let mut woken = Vec::new();
        for bucket in &mut self.buckets {
            woken.extend(bucket.drain_space(space));
        }
        woken
    }

    pub fn total_waiters(&self) -> usize {
        self.buckets.iter().map(FutexBucket::len).sum()
    }
}

#[cfg(not(host_model))]
mod kernel {
    use super::*;
    use crate::arch::x86_64::cpu;
    use crate::fs::Errno;
    use crate::mm::uaccess::copy_from_user;
    use crate::scheduler::{
        Dispatch, dispatch_for, signal_pending, switch_dispatch, with_scheduler,
    };
    use crate::sync::IrqSpinMutex;

    const NANOS_PER_TICK: u64 = 1_000_000_000 / crate::time::TICK_HZ as u64;

    static FUTEX_BUCKETS: [IrqSpinMutex<FutexBucket>; FUTEX_BUCKET_COUNT] =
        [const { IrqSpinMutex::new(FutexBucket::new()) }; FUTEX_BUCKET_COUNT];

    enum WaitSetup {
        Retry,
        Interrupted,
        Block(Dispatch, TaskId),
    }

    /// Block the current task while `*uaddr == expected` (for a 4-byte aligned
    /// user `u32`), optionally timing out after `timeout_ns` nanoseconds.
    pub fn wait(
        space: AddressSpaceId,
        uaddr: u64,
        expected: u32,
        timeout_ns: Option<u64>,
    ) -> Result<(), Errno> {
        if uaddr & 3 != 0 {
            return Err(Errno::EINVAL);
        }
        let key = FutexKey::new(space, uaddr);
        let bucket = &FUTEX_BUCKETS[key.bucket_index()];
        let deadline_ns = timeout_ns.map(|ns| crate::time::now_ns().saturating_add(ns));
        let mut slept_once = false;

        loop {
            if super::super::lifecycle::thread_should_stop() || signal_pending() {
                return Err(Errno::EINTR);
            }

            // 1. Snapshot wake_seq under the bucket lock.
            let seq = bucket.lock().wake_seq();

            // 2. Read user memory with zero locks held and interrupts enabled
            //    so CoW or demand-paging `#PF` can run safely.
            let mut bytes = [0u8; 4];
            copy_from_user(&mut bytes, uaddr).map_err(|_| Errno::EFAULT)?;
            if u32::from_le_bytes(bytes) != expected {
                return if slept_once {
                    Ok(())
                } else {
                    Err(Errno::EAGAIN)
                };
            }

            // 3. Check monotonic deadline and compute a conservative tick
            //    target (+1 tick so a call just before a tick edge never
            //    returns ETIMEDOUT early).
            let deadline_tick = if let Some(dl_ns) = deadline_ns {
                let now = crate::time::now_ns();
                if now >= dl_ns {
                    return Err(Errno::ETIMEDOUT);
                }
                let ticks = (dl_ns - now).div_ceil(NANOS_PER_TICK).saturating_add(1);
                Some(crate::time::ticks().saturating_add(ticks))
            } else {
                None
            };

            // 4. Re-check wake_seq and pending signals/exit under the bucket
            //    lock + scheduler lock before parking.
            let interrupts_were_enabled = cpu::interrupts_enabled();
            cpu::cli();
            let now = crate::time::now_ns();
            let setup = {
                let mut guard = bucket.lock();
                if guard.wake_seq() != seq {
                    WaitSetup::Retry
                } else {
                    with_scheduler(|scheduler| {
                        let current = scheduler.current().expect("futex wait without task");
                        if super::super::lifecycle::should_interrupt_current_locked(scheduler) {
                            return WaitSetup::Interrupted;
                        }
                        if !guard.try_enqueue(seq, current, key) {
                            return WaitSetup::Retry;
                        }
                        if let Some(deadline) = deadline_tick {
                            scheduler
                                .sleep_current_interruptibly(deadline, now)
                                .expect("invalid timed futex block transition");
                        } else {
                            scheduler
                                .block_current_on_futex(now)
                                .expect("invalid futex block transition");
                        }
                        let next = scheduler.current().expect("futex wait has no idle task");
                        WaitSetup::Block(dispatch_for(scheduler, current, next), current)
                    })
                }
            };

            match setup {
                WaitSetup::Retry => {
                    if interrupts_were_enabled {
                        cpu::sti();
                    }
                    continue;
                }
                WaitSetup::Interrupted => {
                    if interrupts_were_enabled {
                        cpu::sti();
                    }
                    return Err(Errno::EINTR);
                }
                WaitSetup::Block(dispatch, current) => {
                    switch_dispatch(dispatch, interrupts_were_enabled);
                    slept_once = true;
                    if super::super::lifecycle::thread_should_stop() {
                        let _ = bucket.lock().cancel_waiter(current);
                        return Err(Errno::EINTR);
                    }
                    let was_still_queued = bucket.lock().cancel_waiter(current);
                    if !was_still_queued {
                        return Ok(());
                    }
                    if signal_pending() {
                        return Err(Errno::EINTR);
                    }
                    if let Some(dl_ns) = deadline_ns {
                        if crate::time::now_ns() >= dl_ns {
                            return Err(Errno::ETIMEDOUT);
                        }
                        // Rare clock skew before deadline_ns: re-check and
                        // finish waiting out the remaining nanoseconds.
                        continue;
                    }
                    return Ok(());
                }
            }
        }
    }

    /// Wake up to `max_wake` genuinely blocked waiters parked on `(space, uaddr)`.
    pub fn wake(space: AddressSpaceId, uaddr: u64, max_wake: usize) -> usize {
        if uaddr & 3 != 0 || max_wake == 0 {
            return 0;
        }
        let key = FutexKey::new(space, uaddr);
        let bucket = &FUTEX_BUCKETS[key.bucket_index()];
        let mut guard = bucket.lock();
        with_scheduler(|scheduler| {
            guard.wake_matching_if(key, max_wake, |task| scheduler.wake_futex_waiter(task))
        })
    }

    /// Wake every waiter associated with `space` (e.g. on process exit or
    /// `execve`).
    pub fn wake_space(space: AddressSpaceId) -> usize {
        let mut count = 0usize;
        for bucket in &FUTEX_BUCKETS {
            let mut guard = bucket.lock();
            let woken = guard.drain_space(space);
            if woken.is_empty() {
                continue;
            }
            with_scheduler(|scheduler| {
                for task in woken {
                    if scheduler.wake_futex_waiter(task) {
                        count += 1;
                    }
                }
            });
        }
        count
    }
}

#[cfg(not(host_model))]
pub use kernel::{wait, wake, wake_space};
