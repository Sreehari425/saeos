use super::*;

pub fn exit_current(status: ExitStatus) -> ! {
    exit_group(status)
}

/// Terminate every thread in the current process with `status`.
pub fn exit_group(status: ExitStatus) -> ! {
    let (siblings, space) = with_scheduler(|scheduler| {
        let Some(current) = scheduler.current() else {
            return (Vec::new(), None);
        };
        let Some(task) = scheduler.task(current) else {
            return (Vec::new(), None);
        };
        let space = task.address_space;
        let Some(pid) = task.process_id else {
            return (Vec::new(), space);
        };
        let mut table = PROCESSES.lock();
        let siblings = if let Some(process) = table.process_mut(pid) {
            if process.group_exit_status.is_none() {
                process.group_exit_status = Some(status);
            }
            process
                .threads
                .iter()
                .copied()
                .filter(|&tid| tid != current)
                .collect()
        } else {
            Vec::new()
        };
        (siblings, space)
    });
    if let Some(space) = space {
        futex::wake_space(space);
    }
    wake_signaled(&siblings);
    exit_thread(status)
}

/// Terminate only the calling thread (`SYS_EXIT`).
///
/// Clears `*clear_child_tid` and wakes one futex waiter (for `join`) before
/// leaving user memory behind. Process-wide resources (files, TTY session,
/// reparenting, zombie status) are torn down only by the last live thread.
pub fn exit_thread(status: ExitStatus) -> ! {
    // Handle `CLONE_CHILD_CLEARTID` with interrupts enabled and no locks held
    // so user-memory `#PF` (CoW / demand paging) can execute safely.
    let (pid, space, clear_tid) = with_scheduler(|scheduler| {
        let current = scheduler
            .current()
            .expect("exit_thread without current task");
        let task = scheduler.task_mut(current).expect("current task exists");
        let clear_tid = task.clear_child_tid.take();
        (task.process_id, task.address_space, clear_tid)
    });
    if let (Some(space), Some(tid_addr)) = (space, clear_tid) {
        let _ = crate::mm::uaccess::copy_to_user(tid_addr, &0u32.to_le_bytes());
        futex::wake(space, tid_addr, 1);
    }

    // Atomically decide whether this thread is the last live thread of `pid`.
    // Exactly one exiting thread observes `is_last == true`.
    let (is_last, final_status) = if let Some(pid) = pid {
        let mut table = PROCESSES.lock();
        if let Some(process) = table.process_mut(pid) {
            let is_last = process.mark_thread_exiting();
            let final_status = process.group_exit_status.unwrap_or(status);
            (is_last, final_status)
        } else {
            (true, status)
        }
    } else {
        (true, status)
    };

    // Keep the exiting stack from receiving a timer frame after its TCB has
    // become terminal and the scheduler has selected its replacement.
    cpu::cli();

    if is_last {
        if let Some(space) = space {
            futex::wake_space(space);
        }
        if let Some(process) = pid {
            // A zombie retains its exit status, but must not retain open files.
            // Endpoint drops can signal other processes and wake their waits.
            let files = PROCESSES
                .lock()
                .process(process)
                .map(|record| record.files.clone());
            if let Some(files) = files {
                let _ = files.close_range(0, u32::MAX);
            }
            crate::fs::physical_tty::detach_session(process);
            crate::fs::pty::detach_session(process);
        }
    }

    let now = crate::time::now_ns();
    let dispatch = with_scheduler(|scheduler| {
        let current = scheduler.current().expect("exit without current task");
        let next = scheduler
            .exit_current(final_status, now)
            .ok()
            .flatten()
            .or_else(|| scheduler.idle_task())
            .expect("exit has no replacement task");
        dispatch_for(scheduler, current, next)
    });
    scheduler_debug(format_args!(
        "task exit status={} last={is_last}",
        final_status.0
    ));
    if is_last {
        if pid == Some(crate::process::INIT_PID) {
            crate::init::init_exited(final_status);
        }
        // Orphans go to init, which collects them; wake it in case some
        // already exited.
        if let Some(process) = pid {
            PROCESSES
                .lock()
                .reparent_children(process, crate::process::INIT_PID);
            wake_all(&CHILD_WAIT);
        }
    }
    wake_one(&REAPER_WAIT);
    if is_last && let Some(process) = pid {
        let waiters = {
            let mut table = PROCESSES.lock();
            let _ = table.exit(process, final_status);
            table
                .process(process)
                .map(|record| record.child_waiters.clone())
                .unwrap_or_default()
        };
        if !waiters.is_empty() {
            with_scheduler(|scheduler| {
                for waiter in waiters {
                    let _ = scheduler.wake_task(waiter);
                }
            });
        }
    }
    assert_switch_boundary_unlocked();
    match dispatch {
        Dispatch::Same => unreachable!("an exiting task must never be re-selected"),
        // The exiting task's FPU state is never needed again, but `outgoing_on_cpu`
        // must still be released by `finish_task_switch` after leaving its stack.
        Dispatch::Voluntary(current, next, _, outgoing_on_cpu, target) => unsafe {
            prepare_switch(core::ptr::null_mut(), outgoing_on_cpu, &target);
            context::switch_context(&mut *current, &*next);
            loop {
                assert_switch_boundary_unlocked();
                cpu::hlt();
            }
        },
        Dispatch::Interrupt(_, stack_pointer, _, outgoing_on_cpu, target) => unsafe {
            prepare_switch(core::ptr::null_mut(), outgoing_on_cpu, &target);
            context::start_interrupt_context(stack_pointer)
        },
    }
}

/// Terminate every sibling thread in the current process and wait until the
/// reaper has removed them all from `process.threads` (so none still references
/// the old address space) before `execve` commits the new image.
pub fn terminate_siblings_for_exec() -> Result<(), crate::fs::Errno> {
    use crate::fs::Errno;

    let (current, pid, space, siblings) = with_scheduler(|scheduler| {
        let Some(current) = scheduler.current() else {
            return (None, None, None, Vec::new());
        };
        let Some(task) = scheduler.task(current) else {
            return (Some(current), None, None, Vec::new());
        };
        let space = task.address_space;
        let Some(pid) = task.process_id else {
            return (Some(current), None, space, Vec::new());
        };
        let mut table = PROCESSES.lock();
        let Some(process) = table.process_mut(pid) else {
            return (Some(current), Some(pid), space, Vec::new());
        };
        if process.group_exit_status.is_some()
            || process.exec_leader.is_some_and(|leader| leader != current)
        {
            return (Some(current), None, space, Vec::new());
        }
        let siblings: Vec<TaskId> = process
            .threads
            .iter()
            .copied()
            .filter(|&tid| tid != current)
            .collect();
        if !siblings.is_empty() {
            process.exec_leader = Some(current);
        }
        (Some(current), Some(pid), space, siblings)
    });

    let Some(current) = current else {
        return Err(Errno::ESRCH);
    };
    let Some(pid) = pid else {
        // Another thread already won `execve` or initiated `exit_group`.
        return Err(Errno::EINTR);
    };

    if !siblings.is_empty() {
        if let Some(space) = space {
            futex::wake_space(space);
        }
        wake_signaled(&siblings);
        wait_event(&THREAD_EXIT_WAIT, || {
            PROCESSES
                .lock()
                .process(pid)
                .is_none_or(|process| process.threads.len() <= 1)
        });
    }

    let aborted = {
        let mut table = PROCESSES.lock();
        if let Some(process) = table.process_mut(pid) {
            if process.exec_leader == Some(current) {
                process.exec_leader = None;
            }
            process.group_exit_status.is_some() || process.exit_status.is_some()
        } else {
            true
        }
    };
    if aborted {
        return Err(Errno::EINTR);
    }

    with_scheduler(|scheduler| {
        if let Some(task) = scheduler.task_mut(current) {
            task.clear_child_tid = None;
            task.signal_frames.clear();
        }
    });
    Ok(())
}

/// Register a task waiting for this process's exit status. The waiter must
/// already be blocked on its child wait condition; exit will make it runnable.
pub fn register_child_waiter(
    child: ProcessId,
    waiter: TaskId,
) -> Result<(), crate::process::ProcessError> {
    PROCESSES.lock().add_child_waiter(child, waiter)
}

pub fn collect_child_status(
    parent: ProcessId,
    child: ProcessId,
) -> Result<ExitStatus, crate::process::ProcessError> {
    let (status, waiters) = {
        let mut processes = PROCESSES.lock();
        let status = processes.wait_child(parent, child)?;
        let waiters = processes
            .process(child)
            .map(|record| record.child_waiters.clone())
            .unwrap_or_default();
        (status, waiters)
    };
    let mut processes = PROCESSES.lock();
    for waiter in waiters {
        let _ = processes.remove_child_waiter(child, waiter);
    }
    processes.reap_if_empty(child);
    drop(processes);
    release_reaped_spaces();
    Ok(status)
}

/// Free the address spaces of processes reaped so far. Called with no
/// scheduler or process lock held: teardown takes the frame lock.
pub fn release_reaped_spaces() {
    let spaces = PROCESSES.lock().take_released_spaces();
    for space in spaces {
        if let Err(error) = crate::mm::address_space::release(space) {
            crate::kerror!(
                "process: cannot free address space {:?}: {:?}",
                space,
                error
            );
        }
    }
}

/// The current task's process.
fn current_process() -> Option<ProcessId> {
    with_scheduler(|scheduler| {
        scheduler
            .current()
            .and_then(|task| scheduler.task(task))
            .and_then(|task| task.process_id)
    })
}

pub fn current_address_space() -> Option<crate::task::AddressSpaceId> {
    with_scheduler(|scheduler| {
        scheduler
            .current()
            .and_then(|task| scheduler.task(task))
            .and_then(|task| task.address_space)
    })
}

pub fn current_job() -> Option<crate::process::Job> {
    let pid = current_process()?;
    PROCESSES.lock().process(pid).map(|process| process.job)
}

pub fn current_signal_mask() -> u64 {
    with_scheduler(|scheduler| {
        scheduler
            .current()
            .and_then(|task| scheduler.task(task))
            .map_or(0, |task| task.signal_mask)
    })
}

pub fn set_current_signal_mask(mask: u64) -> u64 {
    let sanitized = crate::process::signals::sanitize_mask(mask);
    with_scheduler(|scheduler| {
        let Some(current) = scheduler.current() else {
            return 0;
        };
        let Some(task) = scheduler.task_mut(current) else {
            return 0;
        };
        let old = task.signal_mask;
        task.signal_mask = sanitized;
        old
    })
}

pub fn set_wait_signal_mask(mask: u64) {
    with_scheduler(|scheduler| {
        let current = scheduler.current().expect("pselect without a current task");
        let task = scheduler.task_mut(current).expect("pselect task");
        debug_assert!(task.saved_wait_mask.is_none());
        task.saved_wait_mask = Some(task.signal_mask);
        task.signal_mask = crate::process::signals::sanitize_mask(mask);
    });
}

pub fn set_clear_child_tid(uaddr: Option<u64>) -> u64 {
    with_scheduler(|scheduler| {
        let Some(current) = scheduler.current() else {
            return 0;
        };
        if let Some(task) = scheduler.task_mut(current) {
            task.clear_child_tid = uaddr;
        }
        current.0
    })
}

pub fn thread_should_stop() -> bool {
    pending_group_stop_status().is_some()
}

/// Check under an already-held `SCHEDULER` lock whether the current task has
/// a pending deliverable signal, `group_exit_status`, or sibling `execve`.
///
/// Lock order: `SCHEDULER` (already held) -> `PROCESSES`.
pub(super) fn should_interrupt_current_locked(scheduler: &Scheduler) -> bool {
    let Some(current) = scheduler.current() else {
        return false;
    };
    let Some(task) = scheduler.task(current) else {
        return false;
    };
    let Some(pid) = task.process_id else {
        return false;
    };
    PROCESSES.lock().process(pid).is_some_and(|process| {
        process.group_exit_status.is_some()
            || process.stopped
            || process.exec_leader.is_some_and(|leader| leader != current)
            || process
                .signals
                .next_pending_for(task.pending_signals, task.signal_mask)
                .is_some()
    })
}

/// Update a process signal disposition and scrub any newly-ignored signal bits
/// from every thread's directed `pending_signals` mask.
pub fn set_signal_action(signal: i32, action: crate::process::signals::SignalAction) {
    use crate::process::signals::bit;

    with_scheduler(|scheduler| {
        let Some(current) = scheduler.current() else {
            return;
        };
        let Some(pid) = scheduler.task(current).and_then(|task| task.process_id) else {
            return;
        };
        let threads = {
            let mut processes = PROCESSES.lock();
            let Some(process) = processes.process_mut(pid) else {
                return;
            };
            process.signals.set_action(signal, action);
            if action.ignores(signal) {
                process.threads.clone()
            } else {
                return;
            }
        };
        let clear = !bit(signal);
        for tid in threads {
            if let Some(task) = scheduler.task_mut(tid) {
                task.pending_signals &= clear;
            }
        }
    });
}

fn pending_group_stop_status() -> Option<ExitStatus> {
    with_scheduler(|scheduler| {
        let current = scheduler.current()?;
        let pid = scheduler.task(current)?.process_id?;
        let processes = PROCESSES.lock();
        let process = processes.process(pid)?;
        if let Some(status) = process.group_exit_status {
            return Some(status);
        }
        if process.exec_leader.is_some_and(|leader| leader != current) {
            return Some(ExitStatus(0));
        }
        None
    })
}

pub fn termination_pending() -> Option<i32> {
    with_scheduler(|scheduler| {
        let current = scheduler.current()?;
        let task = scheduler.task(current)?;
        let pid = task.process_id?;
        PROCESSES.lock().process(pid).and_then(|process| {
            process.termination_pending_for(task.pending_signals, task.signal_mask)
        })
    })
}

pub fn signal_pending() -> bool {
    with_scheduler(|scheduler| should_interrupt_current_locked(scheduler))
}

pub fn has_pending_signal_matching(mask: u64) -> bool {
    with_scheduler(|scheduler| {
        let Some(current) = scheduler.current() else {
            return false;
        };
        let Some(task) = scheduler.task(current) else {
            return false;
        };
        let Some(pid) = task.process_id else {
            return false;
        };
        PROCESSES
            .lock()
            .process(pid)
            .is_some_and(|process| process.signals.pending_matching(task.pending_signals, mask))
    })
}

pub fn take_pending_signal_matching(mask: u64) -> Option<i32> {
    with_scheduler(|scheduler| {
        let current = scheduler.current()?;
        let task = scheduler.task_mut(current)?;
        let pid = task.process_id?;
        let mut processes = PROCESSES.lock();
        let process = processes.process_mut(pid)?;
        process
            .signals
            .take_matching(&mut task.pending_signals, mask)
    })
}

pub fn sigint_ignored() -> bool {
    use crate::process::signals::SIGINT;
    current_process().is_some_and(|pid| {
        PROCESSES
            .lock()
            .process(pid)
            .is_some_and(|process| process.signals.action(SIGINT).handler == 1)
    })
}

pub fn exit_if_termination_pending() {
    if let Some(status) = pending_group_stop_status() {
        exit_thread(status);
    }
    if let Some(signal) = termination_pending() {
        exit_group(ExitStatus::killed(signal));
    }
}

pub fn interrupt_group(job: crate::process::Job) {
    let tasks = PROCESSES.lock().interrupt_group(job);
    wake_signaled(&tasks);
}

pub fn signal_group(job: crate::process::Job, signal: i32) {
    let tasks = PROCESSES.lock().signal_group(job, signal);
    wake_signaled(&tasks);
}

pub fn resize_group(job: crate::process::Job) {
    let tasks = PROCESSES.lock().resize_group(job);
    wake_signaled(&tasks);
}

pub fn hangup_terminal(job: crate::process::Job) {
    let tasks = PROCESSES.lock().hangup_terminal(job);
    wake_signaled(&tasks);
}

pub fn is_orphaned_group(job: crate::process::Job) -> bool {
    PROCESSES.lock().is_orphaned_group(job)
}

pub fn signal_ignored_or_blocked(signal: i32) -> bool {
    use crate::process::signals::bit;
    with_scheduler(|scheduler| {
        let Some(current) = scheduler.current() else {
            return false;
        };
        let Some(task) = scheduler.task(current) else {
            return false;
        };
        if task.signal_mask & bit(signal) != 0 {
            return true;
        }
        let Some(pid) = task.process_id else {
            return false;
        };
        PROCESSES
            .lock()
            .process(pid)
            .is_some_and(|process| process.signals.action(signal).handler == 1)
    })
}

/// Send `signal` to every process in process group `pgid`.
pub fn kill_process_group(pgid: ProcessId, signal: i32) -> Result<(), crate::fs::Errno> {
    use crate::fs::Errno;
    use crate::process::signals::is_supported_kill_signal;

    if signal != 0 && !is_supported_kill_signal(signal) {
        return Err(Errno::EINVAL);
    }
    let caller = current_process().ok_or(Errno::ESRCH)?;
    let tasks = {
        let mut table = PROCESSES.lock();
        let caller_uid = table.process(caller).ok_or(Errno::ESRCH)?.credentials.uid;
        let members: Vec<(ProcessId, u32)> = table
            .iter()
            .filter(|p| p.exit_status.is_none() && p.job.group == pgid)
            .map(|p| (p.id, p.credentials.uid))
            .collect();
        if members.is_empty() {
            return Err(Errno::ESRCH);
        }
        let mut permitted = Vec::new();
        for (pid, uid) in members {
            if caller_uid == 0 || caller_uid == uid {
                permitted.push(pid);
            }
        }
        if permitted.is_empty() {
            return Err(Errno::EPERM);
        }
        if signal == 0 {
            return Ok(());
        }
        let mut wake = Vec::new();
        for pid in permitted {
            wake.extend(table.queue_signal_to(pid, signal));
        }
        wake
    };
    wake_signaled(&tasks);
    Ok(())
}

pub fn terminate_child(caller: ProcessId, pid: ProcessId) -> Result<(), crate::fs::Errno> {
    use crate::fs::Errno;
    use crate::process::signals::SIGKILL;

    let tasks = {
        let mut processes = PROCESSES.lock();
        let uid = processes
            .process(caller)
            .ok_or(Errno::ESRCH)?
            .credentials
            .uid;
        let child = processes.process_mut(pid).ok_or(Errno::ESRCH)?;
        if child.parent != Some(caller) || (uid != 0 && uid != child.credentials.uid) {
            return Err(Errno::EPERM);
        }
        if child.exit_status.is_some() || !child.signals.queue_process(SIGKILL) {
            return Ok(());
        }
        child.threads.clone()
    };
    wake_signaled(&tasks);
    Ok(())
}

/// Send `signal` directly to thread `tid` within thread group `tgid`.
pub fn tgkill(tgid: ProcessId, tid: TaskId, signal: i32) -> Result<(), crate::fs::Errno> {
    use crate::fs::Errno;
    use crate::process::signals::{SIGKILL, bit, supported};
    use crate::task::TaskState;

    if signal < 0 || (signal != 0 && signal != SIGKILL && !supported(signal)) {
        return Err(Errno::EINVAL);
    }

    let wake_targets: Vec<TaskId> = with_scheduler(|scheduler| -> Result<Vec<TaskId>, Errno> {
        let caller_tid = scheduler.current().ok_or(Errno::ESRCH)?;
        let caller_pid = scheduler
            .task(caller_tid)
            .and_then(|task| task.process_id)
            .ok_or(Errno::ESRCH)?;

        let mut processes = PROCESSES.lock();
        let caller_uid = processes
            .process(caller_pid)
            .ok_or(Errno::ESRCH)?
            .credentials
            .uid;
        let target_proc = processes.process_mut(tgid).ok_or(Errno::ESRCH)?;
        if caller_uid != 0 && caller_uid != target_proc.credentials.uid {
            return Err(Errno::EPERM);
        }
        if target_proc.exit_status.is_some() || !target_proc.threads.contains(&tid) {
            return Err(Errno::ESRCH);
        }
        if scheduler
            .task(tid)
            .is_none_or(|task| task.state() == TaskState::Exited)
        {
            return Err(Errno::ESRCH);
        }
        if signal == 0 {
            return Ok(Vec::new());
        }
        let action = target_proc.signals.action(signal);
        if signal != SIGKILL && action.ignores(signal) {
            return Ok(Vec::new());
        }
        // Protect PID 1 from fatal signals (matching `ProcessTable::signal_matching`).
        if tgid == crate::process::INIT_PID && (signal == SIGKILL || action.handler == 0) {
            return Err(Errno::EPERM);
        }
        if signal == SIGKILL {
            target_proc.signals.queue_process(SIGKILL);
            return Ok(target_proc.threads.clone());
        }
        drop(processes);

        let target_task = scheduler.task_mut(tid).ok_or(Errno::ESRCH)?;
        target_task.pending_signals |= bit(signal);
        Ok(alloc::vec![tid])
    })?;

    if !wake_targets.is_empty() {
        wake_signaled(&wake_targets);
    }
    Ok(())
}

pub fn signal_process(target: ProcessId, signal: i32) -> Result<(), crate::fs::Errno> {
    use crate::fs::Errno;
    use crate::process::signals::{SIGKILL, is_supported_kill_signal};

    if signal != 0 && !is_supported_kill_signal(signal) {
        return Err(Errno::EINVAL);
    }
    let caller = current_process().ok_or(Errno::ESRCH)?;
    let signaled = {
        let mut table = PROCESSES.lock();
        let caller_uid = table.process(caller).ok_or(Errno::ESRCH)?.credentials.uid;
        let process = table.process(target).ok_or(Errno::ESRCH)?;
        if caller_uid != 0 && caller_uid != process.credentials.uid {
            return Err(Errno::EPERM);
        }
        if signal == 0 || process.exit_status.is_some() {
            return Ok(());
        }
        let action = process.signals.action(signal);
        if target == crate::process::INIT_PID
            && (signal == SIGKILL || (action.handler == 0 && !action.ignores(signal)))
        {
            return Err(Errno::EPERM);
        }
        table.queue_signal_to(target, signal)
    };
    wake_signaled(&signaled);
    Ok(())
}

pub(super) fn wake_signaled(tasks: &[TaskId]) {
    if tasks.is_empty() {
        return;
    }
    with_scheduler(|scheduler| {
        for &task in tasks {
            scheduler.wake_futex_waiter(task);
            scheduler.kick_task_cpu(task);
        }
    });
    // Wait predicates check the pending signal before blocking again.
    wake_all(&CHILD_WAIT);
    wake_all(&JOB_STOP_WAIT);
    crate::fs::physical_tty::wake_readers();
    wake_io();
    crate::time::request_reschedule();
}

enum UserReturnAction {
    Continue,
    ExitThread(ExitStatus),
    ParkStopped(ProcessId),
    Signal(ProcessId, i32, crate::process::signals::SignalAction, u64),
}

/// Run with the selected task's address space and FPU live, on its kernel stack,
/// before the assembly return to user mode. Kernel resume frames are ignored.
#[unsafe(no_mangle)]
pub extern "sysv64" fn saeos_prepare_user_return(
    frame: &mut crate::arch::x86_64::syscall::UserFrame,
) {
    prepare_user_return(frame, None);
}

pub fn prepare_user_return(
    frame: &mut crate::arch::x86_64::syscall::UserFrame,
    restart_syscall: Option<u64>,
) {
    use crate::arch::x86_64::{fpu, syscall::from_user};
    use crate::mm::uaccess::copy_to_user;
    use crate::process::SavedSignal;

    if !from_user(frame.cs) {
        return;
    }
    loop {
        let decision = with_scheduler(|scheduler| {
            let Some(current) = scheduler.current() else {
                return UserReturnAction::Continue;
            };
            let Some(task) = scheduler.task_mut(current) else {
                return UserReturnAction::Continue;
            };
            let Some(pid) = task.process_id else {
                return UserReturnAction::Continue;
            };
            let mut processes = PROCESSES.lock();
            let Some(process) = processes.process_mut(pid) else {
                return UserReturnAction::Continue;
            };
            if let Some(status) = process.group_exit_status {
                return UserReturnAction::ExitThread(status);
            }
            if process.exec_leader.is_some_and(|leader| leader != current) {
                return UserReturnAction::ExitThread(ExitStatus(0));
            }
            if process.stopped {
                return UserReturnAction::ParkStopped(pid);
            }
            let old_mask = task.signal_mask;
            let restored = task.saved_wait_mask.take().unwrap_or(old_mask);
            let Some((signal, action, new_mask)) = process
                .signals
                .take_pending_for(&mut task.pending_signals, old_mask)
            else {
                task.signal_mask = restored;
                return UserReturnAction::Continue;
            };
            task.signal_mask = new_mask;
            UserReturnAction::Signal(pid, signal, action, restored)
        });

        let (pid, signal, action, mask) = match decision {
            UserReturnAction::Continue => return,
            UserReturnAction::ExitThread(status) => exit_thread(status),
            UserReturnAction::ParkStopped(pid) => {
                wait_event(&JOB_STOP_WAIT, || {
                    PROCESSES.lock().process(pid).is_none_or(|p| {
                        !p.stopped || p.group_exit_status.is_some() || p.exit_status.is_some()
                    })
                });
                continue;
            }
            UserReturnAction::Signal(pid, signal, action, mask) => (pid, signal, action, mask),
        };
        if action.ignores(signal) {
            continue;
        }
        if action.handler == 0 {
            if crate::process::signals::is_stop_signal(signal) {
                let wake = PROCESSES.lock().mark_stopped(pid, signal);
                wake_signaled(&wake);
                continue;
            }
            exit_group(ExitStatus::killed(signal));
        }
        // Respect the interrupted SysV red zone and the handler's call alignment.
        const RED_ZONE: u64 = 128;
        const MAX_SIGNAL_DEPTH: usize = 8;
        let stack = frame
            .rsp
            .checked_sub(RED_ZONE)
            .and_then(|address| (address & !15).checked_sub(8));
        let Some(stack) = stack else {
            exit_group(ExitStatus::killed(11));
        };
        if copy_to_user(stack, &action.restorer.to_le_bytes()).is_err() {
            exit_group(ExitStatus::killed(11));
        }
        let mut saved = SavedSignal {
            frame: *frame,
            fpu: FpuState::INITIAL,
            mask,
        };
        if action.flags & crate::process::signals::SA_RESTART != 0
            && let Some(number) = restart_syscall
        {
            // SYSCALL is two bytes. Replay it after the handler, with the
            // original arguments still in the saved registers.
            saved.frame.rip -= 2;
            saved.frame.rax = number;
        }
        // The kernel never uses FPU/SSE registers except to save/restore user state.
        unsafe { fpu::save(&mut saved.fpu) };
        let stored = with_scheduler(|scheduler| {
            let Some(current) = scheduler.current() else {
                return false;
            };
            let Some(task) = scheduler.task_mut(current) else {
                return false;
            };
            if task.signal_frames.len() == MAX_SIGNAL_DEPTH
                || task.signal_frames.try_reserve(1).is_err()
            {
                false
            } else {
                task.signal_frames.push(saved);
                true
            }
        });
        if !stored {
            exit_group(ExitStatus::killed(11));
        }
        frame.rip = action.handler;
        frame.rsp = stack;
        frame.rdi = signal as u64;
        // The interrupted direction flag and single-step state belong to the
        // saved frame. Enter the handler with the normal SysV direction flag.
        frame.rflags &= !((1 << 10) | (1 << 8));
        return;
    }
}

pub fn return_from_signal(
    frame: &mut crate::arch::x86_64::syscall::UserFrame,
) -> Result<(), crate::fs::Errno> {
    use crate::fs::Errno;
    let saved = with_scheduler(|scheduler| -> Result<crate::process::SavedSignal, Errno> {
        let current = scheduler.current().ok_or(Errno::ESRCH)?;
        let task = scheduler.task_mut(current).ok_or(Errno::ESRCH)?;
        let saved = task.signal_frames.pop().ok_or(Errno::EINVAL)?;
        task.signal_mask = crate::process::signals::sanitize_mask(saved.mask);
        Ok(saved)
    })?;
    *frame = saved.frame;
    // This image comes only from FXSAVE in prepare_user_return.
    unsafe { crate::arch::x86_64::fpu::restore(&saved.fpu) };
    Ok(())
}

/// Block until `child` (a child of the current process) has exited and its
/// last thread is retired, then collect its status. The child's address
/// space is freed before this returns.
pub fn wait_child(child: ProcessId) -> Result<ExitStatus, crate::process::ProcessError> {
    let parent = current_process().ok_or(crate::process::ProcessError::UnknownProcess)?;
    {
        let table = PROCESSES.lock();
        let record = table
            .process(child)
            .ok_or(crate::process::ProcessError::UnknownProcess)?;
        if record.parent != Some(parent) {
            return Err(crate::process::ProcessError::UnknownProcess);
        }
    }
    wait_event(&CHILD_WAIT, || {
        PROCESSES
            .lock()
            .process(child)
            .is_none_or(|record| record.exit_status.is_some() && record.threads.is_empty())
    });
    collect_child_status(parent, child)
}

/// Spawn a kernel task in a new child process (of the current process, if
/// any) that runs in `space`, described by `map` (for `brk`/`mmap`): its CR3 is `space`'s root from the first
/// instruction. The space is owned by the process and freed when the
/// process is reaped. This is the shape a user process will have.
pub fn spawn_in_new_process(
    entry: TaskEntry,
    name: &'static str,
    space: crate::mm::paging::AddressSpace,
    map: crate::mm::vma::MemoryMap,
) -> (TaskId, ProcessId) {
    let stack = new_kernel_stack(name);
    let parent = current_process();
    let space = crate::mm::address_space::register_owned_with_map(space, map);
    with_scheduler(|scheduler| {
        let task = scheduler.spawn_kernel_task(entry, name, false, stack);
        let mut processes = PROCESSES.lock();
        let process = match parent {
            Some(parent) => processes
                .create_child(parent, Some(space), task)
                .expect("parent process exists"),
            None => processes.create(Some(space), task),
        };
        drop(processes);
        let record = scheduler
            .task_mut(task)
            .expect("task spawned under this lock");
        record.process_id = Some(process);
        record.address_space = Some(space);
        (task, process)
    })
}

/// Spawn a kernel task in a new process. The process is attached in the
/// same scheduler critical section that makes the task runnable, so the task
/// can never run (and look up its file table) without one.
pub fn spawn_kernel_task(entry: TaskEntry, name: &'static str) -> TaskId {
    let stack = new_kernel_stack(name);
    with_scheduler(|scheduler| {
        let task = scheduler.spawn_kernel_task(entry, name, false, stack);
        // Lock order: scheduler, then the process table.
        let process = PROCESSES.lock().create(None, task);
        scheduler
            .task_mut(task)
            .expect("task spawned under this lock")
            .process_id = Some(process);
        task
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitError {
    /// No such child (or no children at all): ECHILD.
    NoChild,
    Interrupted,
}

/// `wait4`: wait for `target` (or any child, `None`) of the current
/// process to exit and collect it. With `no_hang`, return `None` instead of
/// blocking when no such child has exited yet.
pub fn wait_for_child(
    target: Option<ProcessId>,
    no_hang: bool,
) -> Result<Option<(ProcessId, ExitStatus)>, WaitError> {
    let target = match target {
        Some(pid) => crate::process::WaitTarget::Pid(pid),
        None => crate::process::WaitTarget::Any,
    };
    let options = crate::process::WaitOptions {
        no_hang,
        untraced: false,
        continued: false,
    };
    match wait_for_child_options(target, options)? {
        Some(crate::process::WaitEvent::Exited(pid, status)) => Ok(Some((pid, status))),
        _ => Ok(None),
    }
}

pub fn wait_for_child_options(
    target: crate::process::WaitTarget,
    options: crate::process::WaitOptions,
) -> Result<Option<crate::process::WaitEvent>, WaitError> {
    use crate::process::WaitEvent;

    let parent = current_process().ok_or(WaitError::NoChild)?;
    let poll = || -> Result<Option<WaitEvent>, WaitError> {
        PROCESSES
            .lock()
            .poll_wait_event(parent, target, options)
            .map_err(|_| WaitError::NoChild)
    };
    let event = match poll()? {
        Some(event) => event,
        None if options.no_hang => return Ok(None),
        None => loop {
            wait_event(&CHILD_WAIT, || {
                signal_pending() || !matches!(poll_peek(parent, target, options), Ok(None))
            });
            if signal_pending() {
                return Err(WaitError::Interrupted);
            }
            if let Some(event) = poll()? {
                break event;
            }
        },
    };
    match event {
        WaitEvent::Exited(child, _) => collect_child_status(parent, child)
            .map(|status| Some(WaitEvent::Exited(child, status)))
            .map_err(|_| WaitError::NoChild),
        other => Ok(Some(other)),
    }
}

fn poll_peek(
    parent: ProcessId,
    target: crate::process::WaitTarget,
    options: crate::process::WaitOptions,
) -> Result<Option<()>, WaitError> {
    let table = PROCESSES.lock();
    let Some(record) = table.process(parent) else {
        return Err(WaitError::NoChild);
    };
    let mut matched = false;
    for &child in &record.children {
        let Some(c) = table.process(child) else {
            continue;
        };
        let ok = match target {
            crate::process::WaitTarget::Any => true,
            crate::process::WaitTarget::Pid(pid) => c.id == pid,
            crate::process::WaitTarget::Pgid(pgid) => c.job.group == pgid,
        };
        if !ok {
            continue;
        }
        matched = true;
        if (c.exit_status.is_some() && c.threads.is_empty())
            || (options.untraced && c.stop_signal.is_some())
            || (options.continued && c.continued)
        {
            return Ok(Some(()));
        }
    }
    if !matched {
        Err(WaitError::NoChild)
    } else {
        Ok(None)
    }
}

/// Never runs: a forked task starts from its copied user frame instead.
fn forked_task_entry() -> ! {
    panic!("a forked task resumed through its kernel entry");
}

/// The other half of `fork`: a new process and task whose kernel stack
/// holds `frame` (the parent's syscall frame, with rax = 0). Its first
/// dispatch pops that frame and `iretq`s to user mode, so the child
/// "returns" from fork, with its own copy-on-write address space, FPU
/// state, FS base, file table and cwd.
#[allow(clippy::too_many_arguments)]
pub fn spawn_forked(
    name: &'static str,
    space: crate::mm::paging::AddressSpace,
    map: crate::mm::vma::MemoryMap,
    mut frame: crate::arch::x86_64::syscall::UserFrame,
    fpu: crate::task::FpuState,
    fs_base: u64,
    files: crate::fs::FileTable,
    cwd: alloc::string::String,
) -> Result<ProcessId, crate::fs::Errno> {
    use crate::fs::Errno;

    let stack = new_kernel_stack(name);
    let bounds = crate::task::stack_storage_bounds(&stack);
    let frame_size = core::mem::size_of::<crate::arch::x86_64::syscall::UserFrame>() as u64;
    let frame_address = bounds.top - frame_size;
    frame.rax = 0;
    unsafe {
        (frame_address as *mut crate::arch::x86_64::syscall::UserFrame).write(frame);
    }
    let parent = current_process();
    let (parent_mask, parent_frames) = with_scheduler(|scheduler| {
        scheduler
            .current()
            .and_then(|t| scheduler.task(t))
            .map(|t| (t.signal_mask, t.signal_frames.clone()))
            .unwrap_or_default()
    });
    let space = crate::mm::address_space::register_owned_with_map(space, map);
    let result = with_scheduler(|scheduler| {
        let mut processes = PROCESSES.lock();
        if let Some(parent_pid) = parent {
            let Some(parent_proc) = processes.process(parent_pid) else {
                return Err((Errno::ESRCH, stack));
            };
            if parent_proc.exit_status.is_some()
                || parent_proc.group_exit_status.is_some()
                || parent_proc.exec_leader.is_some()
            {
                return Err((Errno::EINTR, stack));
            }
        }
        let task = scheduler.spawn_kernel_task(forked_task_entry, name, false, stack);
        let process = match parent {
            Some(parent) => processes
                .create_child(parent, Some(space), task)
                .expect("parent process exists"),
            None => processes.create(Some(space), task),
        };
        let record = processes.process_mut(process).expect("just created");
        record.files = alloc::sync::Arc::new(files);
        record.cwd = cwd;
        drop(processes);
        let task = scheduler
            .task_mut(task)
            .expect("task spawned under this lock");
        task.process_id = Some(process);
        task.address_space = Some(space);
        task.fpu = fpu;
        task.fs_base = fs_base;
        task.signal_mask = parent_mask;
        task.signal_frames = parent_frames;
        task.resume_kind = crate::task::ResumeKind::Interrupt;
        task.interrupt_stack_pointer = frame_address;
        Ok(process)
    });
    match result {
        Ok(process) => Ok(process),
        Err((err, stack)) => {
            drop(stack);
            let _ = crate::mm::address_space::release(space);
            Err(err)
        }
    }
}

/// Spawn a new thread sharing the calling process's address space, file table,
/// cwd, credentials, and signal dispositions, with its own kernel stack,
/// user `UserFrame` (already carrying `child_stack`), FPU state, `FS` base,
/// `clear_child_tid`, and inherited signal mask.
#[allow(clippy::too_many_arguments)]
pub fn spawn_thread(
    name: &'static str,
    mut frame: crate::arch::x86_64::syscall::UserFrame,
    fpu: crate::task::FpuState,
    fs_base: u64,
    parent_tidptr: Option<u64>,
    child_tidptr: Option<u64>,
    clear_child_tid: Option<u64>,
) -> Result<TaskId, crate::fs::Errno> {
    use crate::fs::Errno;

    // Validate both TID user pointers before reserving a TID or mutating user memory.
    if let Some(addr) = parent_tidptr {
        crate::mm::uaccess::check_range(addr, 4).map_err(|_| Errno::EFAULT)?;
    }
    if let Some(addr) = child_tidptr {
        crate::mm::uaccess::check_range(addr, 4).map_err(|_| Errno::EFAULT)?;
    }

    let (tid, pid, space, signal_mask) = with_scheduler(|scheduler| -> Result<_, Errno> {
        let current = scheduler.current().ok_or(Errno::ESRCH)?;
        let task = scheduler.task(current).ok_or(Errno::ESRCH)?;
        let pid = task.process_id.ok_or(Errno::ESRCH)?;
        let space = task.address_space.ok_or(Errno::EINVAL)?;
        let signal_mask = task.signal_mask;
        {
            let processes = PROCESSES.lock();
            let process = processes.process(pid).ok_or(Errno::ESRCH)?;
            if process.exit_status.is_some()
                || process.group_exit_status.is_some()
                || process.exec_leader.is_some()
            {
                return Err(Errno::EINTR);
            }
        }
        let tid = scheduler.reserve_task_id();
        if tid.0 == 0 || tid.0 > i32::MAX as u64 {
            return Err(Errno::EAGAIN);
        }
        Ok((tid, pid, space, signal_mask))
    })?;

    // Write TID pointers with zero locks held and BEFORE the child becomes
    // runnable, preventing both `#PF`-under-spinlock and a race with a fast
    // child exiting and zeroing `*clear_child_tid`.
    let tid_bytes = (tid.0 as u32).to_le_bytes();
    if let Some(addr) = parent_tidptr {
        crate::mm::uaccess::copy_to_user(addr, &tid_bytes).map_err(|_| Errno::EFAULT)?;
    }
    if let Some(addr) = child_tidptr {
        crate::mm::uaccess::copy_to_user(addr, &tid_bytes).map_err(|_| Errno::EFAULT)?;
    }

    let stack = new_kernel_stack(name);
    let bounds = crate::task::stack_storage_bounds(&stack);
    let frame_size = core::mem::size_of::<crate::arch::x86_64::syscall::UserFrame>() as u64;
    let frame_address = bounds.top - frame_size;
    frame.rax = 0;
    unsafe {
        (frame_address as *mut crate::arch::x86_64::syscall::UserFrame).write(frame);
    }

    let result = with_scheduler(|scheduler| {
        let mut processes = PROCESSES.lock();
        let Some(process) = processes.process(pid) else {
            return Err((Errno::ESRCH, stack));
        };
        if process.exit_status.is_some()
            || process.group_exit_status.is_some()
            || process.exec_leader.is_some()
        {
            return Err((Errno::EINTR, stack));
        }
        if processes.add_thread(pid, tid).is_err() {
            return Err((Errno::ESRCH, stack));
        }
        drop(processes);
        let spawned = scheduler.spawn_kernel_task_with_id(tid, forked_task_entry, name, stack);
        let task = scheduler
            .task_mut(spawned)
            .expect("thread spawned under this lock");
        task.process_id = Some(pid);
        task.address_space = Some(space);
        task.fpu = fpu;
        task.fs_base = fs_base;
        task.clear_child_tid = clear_child_tid;
        task.signal_mask = signal_mask;
        task.resume_kind = crate::task::ResumeKind::Interrupt;
        task.interrupt_stack_pointer = frame_address;
        Ok(spawned)
    });
    match result {
        Ok(tid) => Ok(tid),
        Err((err, stack)) => {
            drop(stack);
            Err(err)
        }
    }
}
