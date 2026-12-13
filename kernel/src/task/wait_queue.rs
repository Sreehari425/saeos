use super::TaskId;
use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicU64, Ordering};

/// Wait-queue IDs at or above this threshold are dynamically allocated
/// (e.g. per-lock or per-slot wait queues) and are omitted from the static
/// shell snapshot table.
pub const DYNAMIC_WAIT_ID_BASE: u64 = 0x1000;

static NEXT_DYNAMIC_WAIT_ID: AtomicU64 = AtomicU64::new(DYNAMIC_WAIT_ID_BASE);

pub struct WaitQueue {
    pub id: u64,
    pub(super) tasks: VecDeque<TaskId>,
    /// Monotonic sequence incremented on every wake attempt (even when empty)
    /// so SMP waiters can detect a wake that raced between `check()` and lock.
    wake_seq: u64,
}

impl WaitQueue {
    pub const fn new(id: u64) -> Self {
        Self {
            id,
            tasks: VecDeque::new(),
            wake_seq: 0,
        }
    }

    pub fn new_dynamic() -> Self {
        let id = NEXT_DYNAMIC_WAIT_ID.fetch_add(1, Ordering::Relaxed);
        Self::new(id)
    }

    pub const fn is_dynamic(&self) -> bool {
        self.id >= DYNAMIC_WAIT_ID_BASE
    }

    pub fn wake_seq(&self) -> u64 {
        self.wake_seq
    }

    pub fn note_wake(&mut self) {
        self.wake_seq = self.wake_seq.wrapping_add(1);
    }

    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    pub(super) fn remove(&mut self, task: TaskId) -> bool {
        if let Some(index) = self.tasks.iter().position(|queued| *queued == task) {
            self.tasks.remove(index);
            true
        } else {
            false
        }
    }
}

impl Drop for WaitQueue {
    fn drop(&mut self) {
        #[cfg(not(test))]
        debug_assert!(
            !self.is_dynamic() || self.tasks.is_empty(),
            "dynamic WaitQueue {} dropped with {} blocked task(s)",
            self.id,
            self.tasks.len()
        );
    }
}
