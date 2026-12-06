use super::*;

pub fn exit_current(status: ExitStatus) -> ! {
    // Keep the exiting stack from receiving a timer frame after its TCB has
    // become terminal and the scheduler has selected its replacement.
    cpu::cli();
    if let Some(process) = current_process() {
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
    let now = crate::time::now_ns();
    let (dispatch, process) = with_scheduler(|scheduler| {
        let current = scheduler.current().expect("exit without current task");
        let process = scheduler.task(current).and_then(|task| task.process_id);
        let next = scheduler
            .exit_current(status, now)
            .ok()
            .flatten()
            .or_else(|| scheduler.idle_task())
            .expect("exit has no replacement task");
        (dispatch_for(scheduler, current, next), process)
    });
    scheduler_debug(format_args!("task exit status={}", status.0));
    if process == Some(crate::process::INIT_PID) {
        crate::init::init_exited(status);
    }
    // Orphans go to init, which collects them; wake it in case some
    // already exited.
    if let Some(process) = process {
        PROCESSES
            .lock()
            .reparent_children(process, crate::process::INIT_PID);
        wake_all(&CHILD_WAIT);
    }
    wake_one(&REAPER_WAIT);
    if let Some(process) = process {
        let waiters = {
            let mut table = PROCESSES.lock();
            let _ = table.exit(process, status);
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

pub fn current_job() -> Option<crate::process::Job> {
    let pid = current_process()?;
    PROCESSES.lock().process(pid).map(|process| process.job)
}

pub fn termination_pending() -> Option<i32> {
    current_process().and_then(|pid| {
        PROCESSES
            .lock()
            .process(pid)
            .and_then(|process| process.termination_pending())
    })
}

pub fn signal_pending() -> bool {
    current_process().is_some_and(|pid| {
        PROCESSES
            .lock()
            .process(pid)
            .is_some_and(|process| process.signals.next_pending().is_some())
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
    if let Some(signal) = termination_pending() {
        exit_current(ExitStatus::killed(signal));
    }
}

pub fn interrupt_group(job: crate::process::Job) {
    let tasks = PROCESSES.lock().interrupt_group(job);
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
        if child.exit_status.is_some() || !child.signals.queue(SIGKILL) {
            return Ok(());
        }
        child.threads.clone()
    };
    wake_signaled(&tasks);
    Ok(())
}

fn wake_signaled(tasks: &[TaskId]) {
    if tasks.is_empty() {
        return;
    }
    with_scheduler(|scheduler| {
        for &task in tasks {
            scheduler.interrupt_sleep(task);
        }
    });
    // Wait predicates check the pending signal before blocking again.
    wake_all(&CHILD_WAIT);
    crate::fs::physical_tty::wake_readers();
    wake_io();
    crate::time::request_reschedule();
}

/// Run with the selected task's address space and FPU live, on its kernel stack,
/// before the assembly return to user mode. Kernel resume frames are ignored.
#[unsafe(no_mangle)]
pub extern "sysv64" fn saeos_prepare_user_return(
    frame: &mut crate::arch::x86_64::syscall::UserFrame,
) {
    use crate::arch::x86_64::{fpu, syscall::from_user};
    use crate::mm::uaccess::copy_to_user;
    use crate::process::SavedSignal;

    if !from_user(frame.cs) {
        return;
    }
    let Some(pid) = current_process() else {
        return;
    };
    let action = PROCESSES
        .lock()
        .process_mut(pid)
        .and_then(|process| process.signals.take_pending());
    let Some((signal, action, mask)) = action else {
        return;
    };
    if action.handler == 0 {
        exit_current(ExitStatus::killed(signal));
    }
    // Respect the interrupted SysV red zone and the handler's call alignment.
    const RED_ZONE: u64 = 128;
    const MAX_SIGNAL_DEPTH: usize = 8;
    let stack = frame
        .rsp
        .checked_sub(RED_ZONE)
        .and_then(|address| (address & !15).checked_sub(8));
    let Some(stack) = stack else {
        exit_current(ExitStatus::killed(11));
    };
    if copy_to_user(stack, &action.restorer.to_le_bytes()).is_err() {
        exit_current(ExitStatus::killed(11));
    }
    let mut saved = SavedSignal {
        frame: *frame,
        fpu: FpuState::INITIAL,
        mask,
    };
    // The kernel never uses FPU/SSE registers except to save/restore user state.
    unsafe { fpu::save(&mut saved.fpu) };
    let stored = {
        let mut processes = PROCESSES.lock();
        let frames = &mut processes
            .process_mut(pid)
            .expect("current process exists")
            .signal_frames;
        if frames.len() == MAX_SIGNAL_DEPTH || frames.try_reserve(1).is_err() {
            false
        } else {
            frames.push(saved);
            true
        }
    };
    if !stored {
        exit_current(ExitStatus::killed(11));
    }
    frame.rip = action.handler;
    frame.rsp = stack;
    frame.rdi = signal as u64;
    // The interrupted direction flag and single-step state belong to the
    // saved frame. Enter the handler with the normal SysV direction flag.
    frame.rflags &= !((1 << 10) | (1 << 8));
}

pub fn return_from_signal(
    frame: &mut crate::arch::x86_64::syscall::UserFrame,
) -> Result<(), crate::fs::Errno> {
    use crate::fs::Errno;
    let pid = current_process().ok_or(Errno::ESRCH)?;
    let saved = {
        let mut processes = PROCESSES.lock();
        let process = processes.process_mut(pid).ok_or(Errno::ESRCH)?;
        let saved = process.signal_frames.pop().ok_or(Errno::EINVAL)?;
        process.signals.set_blocked(saved.mask);
        saved
    };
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
    let parent = current_process().ok_or(WaitError::NoChild)?;
    // The child to collect, if one is ready.
    let ready = || -> Result<Option<ProcessId>, WaitError> {
        let table = PROCESSES.lock();
        match target {
            Some(child) => {
                let record = table.process(child).ok_or(WaitError::NoChild)?;
                if record.parent != Some(parent) {
                    return Err(WaitError::NoChild);
                }
                Ok((record.exit_status.is_some() && record.threads.is_empty()).then_some(child))
            }
            None if !table.has_children(parent) => Err(WaitError::NoChild),
            None => Ok(table.exited_child(parent)),
        }
    };
    let child = match ready()? {
        Some(child) => child,
        None if no_hang => return Ok(None),
        None => {
            wait_event(&CHILD_WAIT, || {
                signal_pending() || !matches!(ready(), Ok(None))
            });
            if signal_pending() {
                return Err(WaitError::Interrupted);
            }
            ready()?.ok_or(WaitError::NoChild)?
        }
    };
    collect_child_status(parent, child)
        .map(|status| Some((child, status)))
        .map_err(|_| WaitError::NoChild)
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
) -> ProcessId {
    let stack = new_kernel_stack(name);
    let bounds = crate::task::stack_storage_bounds(&stack);
    let frame_size = core::mem::size_of::<crate::arch::x86_64::syscall::UserFrame>() as u64;
    let frame_address = bounds.top - frame_size;
    frame.rax = 0;
    unsafe {
        (frame_address as *mut crate::arch::x86_64::syscall::UserFrame).write(frame);
    }
    let parent = current_process();
    let space = crate::mm::address_space::register_owned_with_map(space, map);
    with_scheduler(|scheduler| {
        let task = scheduler.spawn_kernel_task(forked_task_entry, name, false, stack);
        let mut processes = PROCESSES.lock();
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
        task.resume_kind = crate::task::ResumeKind::Interrupt;
        task.interrupt_stack_pointer = frame_address;
        process
    })
}
