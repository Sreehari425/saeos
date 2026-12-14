//! Scheduler façade and interrupt-safe ownership boundary.
//!
//! Lock order: a wait queue (`IrqSpinMutex<WaitQueue>`), then `SCHEDULER`,
//! then `PROCESSES`. All are interrupt-disabling, so the timer and keyboard
//! handlers may take them. No lock may be held across a context switch.

use crate::arch::x86_64::{context, cpu, interrupt_controller, pic};
use crate::process::{ProcessSnapshot, ProcessTable};
use crate::sync::IrqSpinMutex;
use alloc::vec::Vec;

use crate::task::{
    BlockReason, DispatchDecision, ExitStatus, FpuState, ProcessId, ResumeContext, ResumeKind,
    Scheduler, SchedulerStats, StackStorage, SwitchTarget, TaskEntry, TaskId, TaskSnapshot,
    VoluntaryContext, WaitQueue,
};

mod dispatch;
pub mod futex;
mod lifecycle;
#[cfg(feature = "scheduler-selftest")]
mod selftest;
mod wait;

use dispatch::{
    Dispatch, assert_switch_boundary_unlocked, dispatch_for, prepare_switch, switch_dispatch,
};
pub use dispatch::{TimerDispatch, user_preemptions};
pub use lifecycle::{
    WaitError, collect_child_status, exit_current, exit_group, exit_thread, register_child_waiter,
    release_reaped_spaces, spawn_forked, spawn_in_new_process, spawn_kernel_task, spawn_thread,
    terminate_siblings_for_exec, wait_child, wait_for_child, wait_for_child_options,
};
pub use lifecycle::{
    current_address_space, current_job, current_signal_mask, exit_if_termination_pending,
    hangup_terminal, interrupt_group, is_orphaned_group, kill_process_group, prepare_user_return,
    resize_group, return_from_signal, saeos_prepare_user_return, set_clear_child_tid,
    set_current_signal_mask, set_signal_action, set_wait_signal_mask, sigint_ignored, signal_group,
    has_pending_signal_matching, signal_ignored_or_blocked, signal_pending, signal_process,
    take_pending_signal_matching, terminate_child, tgkill,
    thread_should_stop,
};
#[cfg(feature = "scheduler-selftest")]
pub use selftest::{selftest_passed, start_selftest};
pub use wait::exit;
pub use wait::{
    sleep_ms, sleep_until, sleep_until_interruptible, wait_event, wait_io, wake_all, wake_io,
    wake_one, yield_now,
};

/// The scheduler is single-CPU for now. Access is still protected by an
/// interrupt-disabling lock so a timer IRQ cannot recursively acquire it.
pub static SCHEDULER: IrqSpinMutex<Scheduler> = IrqSpinMutex::new(Scheduler::new());
pub static PROCESSES: IrqSpinMutex<ProcessTable> = IrqSpinMutex::new(ProcessTable::new());
static WAIT_QUEUE_SNAPSHOT: IrqSpinMutex<Vec<(u64, usize)>> = IrqSpinMutex::new(Vec::new());

/// Wait-queue ids, for diagnostics.
pub const REAPER_WAIT_ID: u64 = 1;
pub const CONSOLE_READ_WAIT_ID: u64 = 2;
pub const BOOT_TEST_WAIT_ID: u64 = 3;
pub const CHILD_WAIT_ID: u64 = 4;
pub const SOUND_WAIT_ID: u64 = 5;
pub const CONSOLE_INTERRUPT_WAIT_ID: u64 = 6;
pub const IO_WAIT_ID: u64 = 7;
pub const DISPLAY_READ_WAIT_ID: u64 = 8;
pub const SERIAL_READ_WAIT_ID: u64 = 9;
pub const THREAD_EXIT_WAIT_ID: u64 = 10;
pub const SECOND_DISPLAY_READ_WAIT_ID: u64 = 11;
pub const JOB_STOP_WAIT_ID: u64 = 12;

/// The reaper sleeps here; `exit_current` wakes it.
pub static REAPER_WAIT: IrqSpinMutex<WaitQueue> = IrqSpinMutex::new(WaitQueue::new(REAPER_WAIT_ID));
/// Parents waiting for a child; woken whenever the reaper retires a thread.
pub static CHILD_WAIT: IrqSpinMutex<WaitQueue> = IrqSpinMutex::new(WaitQueue::new(CHILD_WAIT_ID));
/// Threads waiting for sibling teardown (e.g. `execve`); woken when the reaper
/// removes a retired thread from its process.
pub static THREAD_EXIT_WAIT: IrqSpinMutex<WaitQueue> =
    IrqSpinMutex::new(WaitQueue::new(THREAD_EXIT_WAIT_ID));
/// Threads parked in a job-control stop (`SIGSTOP`/`SIGTSTP`/`SIGTTIN`/`SIGTTOU`).
pub static JOB_STOP_WAIT: IrqSpinMutex<WaitQueue> =
    IrqSpinMutex::new(WaitQueue::new(JOB_STOP_WAIT_ID));

/// Scheduler tracing at `Debug` level; `loglevel debug` in the shell (or the
/// `scheduler-debug` feature, which makes Debug the default) turns it on.
fn scheduler_debug(message: core::fmt::Arguments<'_>) {
    crate::kdebug!("[SCHED] {}", message);
}
/// Look up a stack's owner from a fault handler: never blocks, and gives up
/// if the scheduler lock is held by the code that faulted.
pub fn try_task_on_stack(base: u64) -> Option<(TaskId, &'static str)> {
    SCHEDULER.try_lock()?.task_on_stack(base)
}

pub fn current() -> Option<TaskId> {
    SCHEDULER.lock().current()
}

pub fn snapshots() -> Vec<TaskSnapshot> {
    SCHEDULER.lock().snapshots()
}

pub fn stats() -> SchedulerStats {
    SCHEDULER.lock().stats()
}

pub fn run_queue_snapshot() -> Vec<TaskId> {
    SCHEDULER.lock().run_queue().to_vec()
}

pub fn sleepers_snapshot() -> Vec<(u64, TaskId)> {
    SCHEDULER.lock().sleepers().to_vec()
}

pub fn process_snapshots() -> Vec<ProcessSnapshot> {
    PROCESSES.lock().snapshots()
}

pub fn waitqueue_snapshots() -> Vec<(u64, usize)> {
    WAIT_QUEUE_SNAPSHOT.lock().clone()
}

/// Track queue lengths for the shell. Only the blocking path (task
/// context) may add an entry; wake paths, which can run in an interrupt
/// handler, only update existing ones so they never allocate.
fn record_waitqueue(queue: &WaitQueue, may_insert: bool) {
    if queue.is_dynamic() {
        return;
    }
    let mut snapshots = WAIT_QUEUE_SNAPSHOT.lock();
    if let Some((_, length)) = snapshots.iter_mut().find(|(id, _)| *id == queue.id) {
        *length = queue.len();
    } else if may_insert {
        snapshots.push((queue.id, queue.len()));
    }
}

/// Change a task's nice value (-20..=19).
pub fn set_nice(task: TaskId, nice: i8) -> Result<(), crate::task::SchedulerError> {
    with_scheduler(|scheduler| scheduler.set_nice(task, nice))
}

pub fn set_address_space(
    task: TaskId,
    address_space: Option<crate::task::AddressSpaceId>,
) -> Result<(), crate::task::SchedulerError> {
    let process = with_scheduler(|scheduler| {
        scheduler
            .task(task)
            .ok_or(crate::task::SchedulerError::UnknownTask)
            .map(|record| record.process_id)
    })?;
    if let Some(process) = process {
        PROCESSES
            .lock()
            .set_address_space(process, address_space)
            .map_err(|_| crate::task::SchedulerError::UnknownTask)?;
    }
    with_scheduler(|scheduler| scheduler.set_address_space(task, address_space))
}

/// Execute a scheduler operation with interrupts excluded. The operation must
/// not perform a context switch while this guard is alive; callers must release
/// it before switching stacks, restoring an interrupt frame, or halting.
///
/// Any remote CPUs flagged for preemption or idle wakeup during `operation`
/// receive `IPI_RESCHEDULE` immediately after `SCHEDULER.lock()` is released.
pub fn with_scheduler<R>(operation: impl FnOnce(&mut Scheduler) -> R) -> R {
    let (result, ipi_mask) = {
        let mut scheduler = SCHEDULER.lock();
        let result = operation(&mut scheduler);
        let ipi_mask = scheduler.take_pending_ipi_mask(crate::arch::x86_64::percpu::cpu_index());
        (result, ipi_mask)
    };
    if ipi_mask != 0 && crate::arch::x86_64::smp::is_scheduler_released() {
        kick_reschedule_cpus(ipi_mask);
    }
    result
}

fn kick_reschedule_cpus(mut mask: u64) {
    while mask != 0 {
        let cpu_idx = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        crate::arch::x86_64::smp::send_reschedule_ipi(cpu_idx);
    }
}

/// Allocate a guarded kernel stack. Called before taking the scheduler lock:
/// stack setup maps pages, and the scheduler must never call into the memory
/// manager while locked.
pub(crate) fn new_kernel_stack(name: &str) -> StackStorage {
    crate::mm::kvm::KernelStackAllocation::new()
        .unwrap_or_else(|error| panic!("no kernel stack for task '{name}': {error:?}"))
}

pub fn init() {
    let online_cpus = crate::arch::x86_64::percpu::online_count();
    let mut idle_stacks = Vec::with_capacity(online_cpus);
    for _ in 0..online_cpus {
        idle_stacks.push(new_kernel_stack("idle"));
    }
    let shell_stack = new_kernel_stack("shell");
    let reaper_stack = new_kernel_stack("reaper");

    let (idles, shell, reaper) = with_scheduler(|scheduler| {
        scheduler.set_cpu_count(online_cpus);
        let mut idles = Vec::with_capacity(online_cpus);
        for (cpu_idx, stack) in idle_stacks.into_iter().enumerate() {
            let idle = scheduler.spawn_idle_task_for_cpu(cpu_idx, idle_task, "idle", stack);
            idles.push(idle);
        }
        // PID 1: the unattended boot test, or kernel_init, which starts the
        // userspace init program (or the kernel shell with saeos.kshell).
        #[cfg(feature = "boot-test")]
        let (shell_entry, shell_name): (TaskEntry, _) = (crate::boot_test::run, "boot-test");
        #[cfg(not(feature = "boot-test"))]
        let (shell_entry, shell_name): (TaskEntry, _) = (crate::init::kernel_init, "init");
        let shell = scheduler.spawn_kernel_task(shell_entry, shell_name, false, shell_stack);
        let reaper = scheduler.spawn_kernel_task(reaper_task, "reaper", false, reaper_stack);
        (idles, shell, reaper)
    });
    attach_task_to_init_process(shell);
    attach_task_to_new_process(reaper);
    for idle in idles {
        attach_task_to_new_process(idle);
    }
    #[cfg(any(
        feature = "mm-guard-test",
        feature = "fault-test",
        feature = "panic-lock-test",
        feature = "user-test"
    ))]
    crate::fault_tests::spawn();
}

#[cfg(not(feature = "scheduler-selftest"))]
pub fn start_selftest() -> Result<(), &'static str> {
    Err("scheduler self-test is disabled in this build")
}

#[cfg(not(feature = "scheduler-selftest"))]
pub fn selftest_passed() -> bool {
    false
}

fn attach_task_to_init_process(task: TaskId) {
    let process = PROCESSES
        .lock()
        .create_init(task)
        .expect("PID 1 is created once");
    with_scheduler(|scheduler| {
        scheduler
            .task_mut(task)
            .expect("new task disappeared before process attachment")
            .process_id = Some(process);
    });
}

fn attach_task_to_new_process(task: TaskId) -> ProcessId {
    let process = PROCESSES.lock().create(None, task);
    with_scheduler(|scheduler| {
        scheduler
            .task_mut(task)
            .expect("new task disappeared before process attachment")
            .process_id = Some(process);
    });
    process
}

pub fn start_first_task() -> ! {
    let now = crate::time::now_ns();
    let next = with_scheduler(|scheduler| scheduler.schedule(now).ok().flatten())
        .expect("scheduler has no initial task");
    // Keep the context in the scheduler's stable task allocation. Copying it
    // onto this firmware-owned stack leaves the restore stub reading from a
    // stack that the final UEFI page map may no longer cover.
    let next_context = with_scheduler(|scheduler| {
        let task = scheduler.task(next).expect("initial task disappeared");
        (
            &task.cpu_context as *const VoluntaryContext,
            task.name,
            task.kernel_stack,
            task.switch_target(),
        )
    });
    scheduler_debug(format_args!(
        "first dispatch task={:?} name={} context={:#x} rsp={:#x} rip={:#x} entry={:#x} stack={:#x}..{:#x}",
        next,
        next_context.1,
        next_context.0 as u64,
        unsafe { (*next_context.0).stack_pointer },
        unsafe { (*next_context.0).instruction_pointer },
        unsafe { (*next_context.0).r12 },
        next_context.2.base,
        next_context.2.top
    ));
    crate::serial_println!(
        "Scheduler: starting {} through voluntary bootstrap.",
        next_context.1
    );
    // Release Application Processors into the scheduler now that CPU 0 has
    // claimed its initial task and all per-CPU idle tasks exist.
    crate::arch::x86_64::smp::release_aps_to_scheduler();
    let mut boot_context = VoluntaryContext::ZERO;
    // The boot context is never resumed, so its FPU state is not saved.
    unsafe { prepare_switch(core::ptr::null_mut(), core::ptr::null(), &next_context.3) };
    unsafe { context::switch_context(&mut boot_context, &*next_context.0) };
    unreachable!("the boot context must never be scheduled");
}

pub fn idle_task() -> ! {
    loop {
        assert_switch_boundary_unlocked();
        cpu::hlt();
    }
}

/// Application Processor entry into the multi-CPU scheduler.
///
/// Called with interrupts disabled after this AP's local APIC timer has been
/// started and `smp::release_aps_to_scheduler()` has fired.
#[cfg(feature = "smp")]
pub fn start_ap() -> ! {
    let cpu_idx = crate::arch::x86_64::percpu::cpu_index();
    let now = crate::time::now_ns();
    let (next_context, target, resume_kind, interrupt_sp) = with_scheduler(|scheduler| {
        let next = scheduler
            .schedule_on_cpu(cpu_idx, now)
            .ok()
            .flatten()
            .or_else(|| scheduler.idle_task_on_cpu(cpu_idx))
            .expect("AP has no idle task");
        let task = scheduler.task(next).expect("AP initial task disappeared");
        let target = task.switch_target();
        let resume_kind = task.resume_kind;
        let interrupt_sp = task.interrupt_stack_pointer;
        let ctx_ptr = &task.cpu_context as *const VoluntaryContext;
        if resume_kind == ResumeKind::Interrupt {
            scheduler
                .task_mut(next)
                .expect("AP initial task disappeared")
                .resume_kind = ResumeKind::Voluntary;
        }
        (ctx_ptr, target, resume_kind, interrupt_sp)
    });
    let mut boot_context = VoluntaryContext::ZERO;
    unsafe { prepare_switch(core::ptr::null_mut(), core::ptr::null(), &target) };
    match resume_kind {
        ResumeKind::Voluntary => unsafe {
            context::switch_context(&mut boot_context, &*next_context);
        },
        ResumeKind::Interrupt => unsafe {
            context::start_interrupt_context(interrupt_sp);
        },
    }
    unreachable!("AP boot context must never be scheduled");
}

pub fn reaper_task() -> ! {
    loop {
        wait_event(&REAPER_WAIT, || {
            with_scheduler(|scheduler| scheduler.has_exited_tasks())
        });
        let mut reaped_any = false;
        while let Some(task) = with_scheduler(|scheduler| {
            let task = scheduler.reap_one().ok().flatten()?;
            if let Some(pid) = task.process_id
                && let Some(process) = PROCESSES.lock().process_mut(pid)
            {
                process.retired_cpu_ns = process
                    .retired_cpu_ns
                    .saturating_add(task.scheduler_entity.exec_runtime);
            }
            Some(task)
        }) {
            reaped_any = true;
            if let Some(process) = task.process_id {
                let signaled = {
                    let mut table = PROCESSES.lock();
                    let retired = table.remove_thread(process, task.task_id) == Ok(true);
                    // Wait4 cannot collect the child before its last task is
                    // retired. Queue SIGCHLD at the same transition.
                    let parent = table.process(process).and_then(|child| {
                        (retired && child.exit_status.is_some())
                            .then_some(child.parent)
                            .flatten()
                    });
                    let signaled = if let Some(parent) =
                        parent.and_then(|pid| table.process_mut(pid))
                        && parent.exit_status.is_none()
                        && parent
                            .signals
                            .queue_process(crate::process::signals::SIGCHLD)
                    {
                        parent.threads.clone()
                    } else {
                        Vec::new()
                    };
                    table.reap_if_empty(process);
                    signaled
                };
                lifecycle::wake_signaled(&signaled);
            }
            // Dropping `task` here frees its stack outside every lock.
            drop(task);
            release_reaped_spaces();
            wake_all(&THREAD_EXIT_WAIT);
            wake_all(&CHILD_WAIT);
        }
        if !reaped_any {
            // An exiting task is still finishing `finish_task_switch` on
            // another CPU (`on_cpu == true`); yield briefly and retry.
            yield_now();
        }
    }
}
