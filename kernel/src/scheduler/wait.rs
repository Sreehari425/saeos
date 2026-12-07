use super::*;
use core::ops::ControlFlow;

static IO_WAIT: IrqSpinMutex<WaitQueue> = IrqSpinMutex::new(WaitQueue::new(IO_WAIT_ID));

pub fn wake_io() {
    wake_all(&IO_WAIT);
}

pub(super) fn expire_io_waiters(now: u64) {
    let mut queue = IO_WAIT.lock();
    if !queue.is_empty()
        && with_scheduler(|scheduler| scheduler.expire_waiters(&mut queue, now)) != 0
    {
        record_waitqueue(&queue, false);
    }
}

pub fn wait_io<T>(check: impl FnMut() -> ControlFlow<T, Option<u64>>) -> T {
    wait_event_with(&IO_WAIT, check)
}

pub fn yield_now() {
    let interrupts_were_enabled = cpu::interrupts_enabled();
    cpu::cli();
    let now = crate::time::now_ns();
    let dispatch = with_scheduler(|scheduler| {
        let (current, next) = scheduler
            .prepare_voluntary_yield(now)
            .expect("yield without task");
        dispatch_for(scheduler, current, next)
    });
    switch_dispatch(dispatch, interrupts_were_enabled)
}

pub fn sleep_until(deadline: u64) {
    sleep_until_inner(deadline, false);
}

pub fn sleep_until_interruptible(deadline: u64) {
    sleep_until_inner(deadline, true);
}

fn sleep_until_inner(deadline: u64, interruptible: bool) {
    let interrupts_were_enabled = cpu::interrupts_enabled();
    cpu::cli();
    let now = crate::time::now_ns();
    let dispatch = with_scheduler(|scheduler| {
        if interruptible && super::lifecycle::should_interrupt_current_locked(scheduler) {
            return Dispatch::Same;
        }
        let current = scheduler.current().expect("sleep without task");
        let parked = if interruptible {
            scheduler.sleep_current_interruptibly(deadline, now)
        } else {
            scheduler.sleep_current_until(deadline, now)
        };
        parked.expect("invalid sleep transition");
        let next = scheduler.current().expect("sleep has no idle task");
        dispatch_for(scheduler, current, next)
    });
    if matches!(dispatch, Dispatch::Same) {
        if interrupts_were_enabled {
            cpu::sti();
        }
        return;
    }
    // Periodic work such as NIC polling can sleep hundreds of times a second.
    crate::ktrace!("[SCHED] task blocked until tick {deadline}");
    switch_dispatch(dispatch, interrupts_were_enabled)
}

pub fn sleep_ms(milliseconds: u64) {
    sleep_until(crate::time::ticks().saturating_add(milliseconds))
}

/// Sleep on `queue` until `condition` holds.
///
/// The condition is checked with interrupts disabled, and they stay
/// disabled through enqueueing on `queue` and switching away. A wake-up from
/// an interrupt handler therefore cannot slip in between the check and the
/// sleep (the single-CPU form of Linux's `prepare_to_wait`). The condition
/// is re-checked after every wake-up, so spurious or shared wake-ups are
/// harmless.
///
/// Lock order: `queue`, then the scheduler. `condition` runs with neither
/// held and must not block.
pub fn wait_event(queue: &'static IrqSpinMutex<WaitQueue>, mut condition: impl FnMut() -> bool) {
    wait_event_with(queue, || {
        if condition() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(None)
        }
    });
}

fn wait_event_with<T>(
    queue: &'static IrqSpinMutex<WaitQueue>,
    mut check: impl FnMut() -> ControlFlow<T, Option<u64>>,
) -> T {
    loop {
        let interrupts_were_enabled = cpu::interrupts_enabled();
        cpu::cli();
        // Snapshot `wake_seq` BEFORE running `check()` (with `queue` unlocked
        // during `check()` to preserve lock order). If another CPU updates the
        // condition and calls `wake_one`/`wake_all` after this snapshot and
        // before we enqueue below, `wake_seq` will have changed and we retry.
        let seq = queue.lock().wake_seq();
        let deadline = match check() {
            ControlFlow::Break(value) => {
                if interrupts_were_enabled {
                    cpu::sti();
                }
                return value;
            }
            ControlFlow::Continue(deadline) => deadline,
        };
        let now = crate::time::now_ns();
        let dispatch = {
            let mut queue = queue.lock();
            if queue.wake_seq() != seq {
                drop(queue);
                if interrupts_were_enabled {
                    cpu::sti();
                }
                continue;
            }
            let dispatch = with_scheduler(|scheduler| {
                let current = scheduler.current().expect("wait without task");
                let reason = deadline.map_or(BlockReason::WaitQueue(queue.id), |deadline| {
                    BlockReason::TimedWaitQueue(queue.id, deadline)
                });
                scheduler
                    .block_current(reason, &mut queue, now)
                    .expect("invalid block transition");
                let next = scheduler.current().expect("wait has no idle task");
                dispatch_for(scheduler, current, next)
            });
            record_waitqueue(&queue, true);
            dispatch
        };
        // Both locks are released; interrupts stay off until the switch.
        switch_dispatch(dispatch, interrupts_were_enabled);
    }
}

/// Wake the longest-waiting task on `queue`. Safe from interrupt handlers.
pub fn wake_one(queue: &'static IrqSpinMutex<WaitQueue>) -> Option<TaskId> {
    let mut queue = queue.lock();
    queue.note_wake();
    if queue.is_empty() {
        return None;
    }
    let woken = with_scheduler(|scheduler| scheduler.wake_one(&mut queue).ok().flatten());
    record_waitqueue(&queue, false);
    woken
}

/// Wake every task on `queue`. Safe from interrupt handlers.
pub fn wake_all(queue: &'static IrqSpinMutex<WaitQueue>) -> usize {
    let mut queue = queue.lock();
    queue.note_wake();
    if queue.is_empty() {
        return 0;
    }
    let woken = with_scheduler(|scheduler| scheduler.wake_all(&mut queue).unwrap_or(0));
    record_waitqueue(&queue, false);
    woken
}

pub fn exit(status: ExitStatus) -> ! {
    exit_current(status)
}
