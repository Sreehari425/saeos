use super::TaskId;
use alloc::collections::VecDeque;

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
