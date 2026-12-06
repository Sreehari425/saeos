use super::*;
use core::sync::atomic::{AtomicBool, Ordering};

/// Called from the assembly timer / reschedule IPI entry while interrupts are
/// disabled. The scheduler lock is released before the assembly path restores
/// the returned task's stack and executes iretq.
#[repr(C)]
pub struct TimerDispatch {
    pub context_pointer: u64,
    pub voluntary: u64,
}

/// Saved interrupt frame: 15 general-purpose registers pushed by the entry
/// stub plus RIP, CS, RFLAGS, RSP, SS (always pushed in long mode).
const INTERRUPT_FRAME_BYTES: u64 = 20 * 8;

/// Timer interrupts that arrived while user code was running.
static USER_PREEMPTIONS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn user_preemptions() -> u64 {
    USER_PREEMPTIONS.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub extern "sysv64" fn saeos_timer_interrupt_rust(stack_pointer: u64) -> TimerDispatch {
    // The entry stub clears DF (user code may have set it).
    debug_assert!(crate::arch::x86_64::cpu::direction_flag_clear());
    let _irq = crate::arch::x86_64::irq::enter();
    // The saved CS sits after the 15 registers and RIP.
    let code_segment = unsafe { *((stack_pointer + 16 * 8) as *const u64) };
    let from_user = crate::arch::x86_64::syscall::from_user(code_segment);
    if from_user {
        USER_PREEMPTIONS.fetch_add(1, Ordering::Relaxed);
    }

    let cpu = crate::arch::x86_64::percpu::current();
    let cpu_idx = cpu.cpu_index as usize;
    cpu.timer_ticks.fetch_add(1, Ordering::Relaxed);

    // Only the BSP (CPU 0) drives the global monotonic tick counter and timer
    // expiry queues so global time advances at exactly TICK_HZ on N CPUs.
    if cpu_idx == 0 {
        crate::time::on_timer_interrupt();
    }
    interrupt_controller::notify_end_of_interrupt(pic::PIC_1_OFFSET);

    let now = crate::time::now_ns();
    if cpu_idx == 0 {
        super::wait::expire_io_waiters(now);
    }
    let ticks = crate::time::ticks();
    preempt_from_irq(cpu_idx, stack_pointer, now, Some(ticks))
}

/// Reschedule IPI (`0xF0`) entry. Wakes idle APs immediately when work enters
/// the run queue and preempts lower-priority tasks on wakeup.
#[unsafe(no_mangle)]
pub extern "sysv64" fn saeos_reschedule_ipi_rust(stack_pointer: u64) -> TimerDispatch {
    debug_assert!(crate::arch::x86_64::cpu::direction_flag_clear());
    let _irq = crate::arch::x86_64::irq::enter();
    interrupt_controller::notify_end_of_interrupt(crate::arch::x86_64::vectors::IPI_RESCHEDULE);

    if !crate::arch::x86_64::smp::is_scheduler_released() {
        return TimerDispatch {
            context_pointer: stack_pointer,
            voluntary: 0,
        };
    }

    let cpu_idx = crate::arch::x86_64::percpu::cpu_index();
    let now = crate::time::now_ns();
    preempt_from_irq(cpu_idx, stack_pointer, now, None)
}

fn preempt_from_irq(
    cpu_idx: usize,
    stack_pointer: u64,
    now: u64,
    timer_ticks: Option<u64>,
) -> TimerDispatch {
    let selected = with_scheduler(|scheduler| {
        if let Some(ticks) = timer_ticks {
            if cpu_idx == 0 {
                scheduler.wake_expired(ticks);
            }
            // Always consume an explicit request, even when the tick alone
            // already asks for a switch.
            let requested = crate::time::take_reschedule_request();
            if !(scheduler.tick_on_cpu(cpu_idx, now) | requested) {
                return None;
            }
        } else {
            let requested = crate::time::take_reschedule_request();
            if !(scheduler.should_preempt_on_ipi(cpu_idx, now) | requested) {
                return None;
            }
        }

        let previous = scheduler.current_on_cpu(cpu_idx);
        if let Some(current) = previous {
            let stack = scheduler
                .task(current)
                .expect("current task disappeared")
                .kernel_stack;
            assert!(
                stack_pointer >= stack.base
                    && stack_pointer.saturating_add(INTERRUPT_FRAME_BYTES) <= stack.top,
                "interrupt frame is outside the current task's kernel stack"
            );
        }

        let next = scheduler.preempt_on_cpu(cpu_idx, stack_pointer, now);
        if Some(next) == previous {
            // Re-selected the interrupted task: keep running on its current
            // stack without clearing `on_cpu` or saving a stale frame.
            scheduler
                .task_mut(next)
                .expect("selected task disappeared")
                .resume_kind = ResumeKind::Voluntary;
            return None;
        }

        let (outgoing_fpu, outgoing_on_cpu) = match previous {
            Some(current) => {
                let prev_task = scheduler
                    .task_mut(current)
                    .expect("current task disappeared");
                (&mut prev_task.fpu as *mut FpuState, prev_task.on_cpu_ptr())
            }
            None => (core::ptr::null_mut(), core::ptr::null()),
        };

        let task = scheduler.task(next).expect("selected task disappeared");
        let target = task.switch_target();
        let resume_kind = task.resume_kind;
        let interrupt_stack_pointer = task.interrupt_stack_pointer;
        let selected_stack = task.kernel_stack;
        let voluntary_context = &task.cpu_context as *const VoluntaryContext as u64;
        let dispatch = match resume_kind {
            ResumeKind::Interrupt => TimerDispatch {
                context_pointer: interrupt_stack_pointer,
                voluntary: 0,
            },
            ResumeKind::Voluntary => TimerDispatch {
                context_pointer: voluntary_context,
                voluntary: 1,
            },
        };
        let selected_context_valid = if dispatch.voluntary != 0 {
            task.cpu_context.stack_pointer >= selected_stack.base
                && task.cpu_context.stack_pointer <= selected_stack.top
        } else {
            dispatch.context_pointer >= selected_stack.base
                && dispatch
                    .context_pointer
                    .saturating_add(INTERRUPT_FRAME_BYTES)
                    <= selected_stack.top
        };
        assert!(
            selected_context_valid,
            "selected task resume context is outside its kernel stack"
        );
        // The saved interrupt frame is one-shot. Once selected, it will be
        // consumed by iretq; a later scheduling point must save a fresh frame
        // or voluntary continuation before this task can be selected again.
        if resume_kind == ResumeKind::Interrupt {
            scheduler
                .task_mut(next)
                .expect("selected task disappeared")
                .resume_kind = ResumeKind::Voluntary;
        }
        Some((dispatch, outgoing_fpu, outgoing_on_cpu, target))
    });

    let Some((dispatch, outgoing_fpu, outgoing_on_cpu, target)) = selected else {
        // Keep running the interrupted task.
        return TimerDispatch {
            context_pointer: stack_pointer,
            voluntary: 0,
        };
    };
    unsafe { prepare_switch(outgoing_fpu, outgoing_on_cpu, &target) };
    dispatch
}

/// Load everything the incoming task needs besides its registers (page
/// tables, kernel stack for user-mode entries, FPU state, FS base) and arm
/// `PerCpu.pending_on_cpu_release` (`gs:[24]`) so assembly `finish_task_switch`
/// clears `outgoing.on_cpu` immediately after `mov rsp, next_rsp`.
///
/// Switching CR3 here (before `finish_task_switch` releases `outgoing.on_cpu`)
/// also guarantees that an exiting task's address space has already cleared
/// this CPU's bit in `active_cpus` before `reaper` can tear it down.
///
/// # Safety
/// The pointers in `target`, `outgoing_fpu`, and `outgoing_on_cpu` must refer
/// to live TCBs, and the context switch must follow without any FPU use in
/// between.
pub(super) unsafe fn prepare_switch(
    outgoing_fpu: *mut FpuState,
    outgoing_on_cpu: *const AtomicBool,
    target: &SwitchTarget,
) {
    crate::arch::x86_64::percpu::current()
        .pending_on_cpu_release
        .store(outgoing_on_cpu as u64, Ordering::Relaxed);
    crate::mm::address_space::activate_if_changed(target.address_space)
        .expect("selected address space is not registered");
    crate::arch::x86_64::gdt::set_kernel_stack(target.kernel_stack_top);
    unsafe { crate::arch::x86_64::fpu::switch(outgoing_fpu, target.fpu) };
    crate::arch::x86_64::cpu::set_fs_base(target.fs_base);
}

pub(super) enum Dispatch {
    /// Current task was re-selected (`current == next`); no switch needed.
    Same,
    Voluntary(
        *mut VoluntaryContext,
        *const VoluntaryContext,
        *mut FpuState,
        *const AtomicBool,
        SwitchTarget,
    ),
    Interrupt(
        *mut VoluntaryContext,
        u64,
        *mut FpuState,
        *const AtomicBool,
        SwitchTarget,
    ),
}

pub(super) fn dispatch_for(scheduler: &mut Scheduler, current: TaskId, next: TaskId) -> Dispatch {
    if current == next {
        return Dispatch::Same;
    }
    let current_task = scheduler
        .task_mut(current)
        .expect("current task disappeared");
    let current_context = &mut current_task.cpu_context as *mut VoluntaryContext;
    let outgoing_fpu = &mut current_task.fpu as *mut FpuState;
    let outgoing_on_cpu = current_task.on_cpu_ptr();
    let target = scheduler
        .task(next)
        .expect("next task disappeared")
        .switch_target();
    let decision = scheduler
        .dispatch_decision(next)
        .expect("next task disappeared");
    match decision {
        DispatchDecision {
            resume_context: ResumeContext::Voluntary(_),
            ..
        } => {
            let next_task = scheduler.task(next).expect("next task disappeared");
            Dispatch::Voluntary(
                current_context,
                &next_task.cpu_context as *const VoluntaryContext,
                outgoing_fpu,
                outgoing_on_cpu,
                target,
            )
        }
        DispatchDecision {
            resume_context: ResumeContext::Interrupt { stack_pointer },
            ..
        } => {
            scheduler
                .task_mut(next)
                .expect("next task disappeared")
                .resume_kind = ResumeKind::Voluntary;
            Dispatch::Interrupt(
                current_context,
                stack_pointer,
                outgoing_fpu,
                outgoing_on_cpu,
                target,
            )
        }
    }
}

pub(super) fn switch_dispatch(dispatch: Dispatch, interrupts_were_enabled: bool) {
    assert_switch_boundary_unlocked();
    match dispatch {
        Dispatch::Same => {
            if interrupts_were_enabled {
                cpu::sti();
            }
        }
        Dispatch::Voluntary(current, next, outgoing_fpu, outgoing_on_cpu, target) => unsafe {
            prepare_switch(outgoing_fpu, outgoing_on_cpu, &target);
            context::switch_context(&mut *current, &*next);
            if interrupts_were_enabled {
                cpu::sti();
            }
        },
        Dispatch::Interrupt(current, stack_pointer, outgoing_fpu, outgoing_on_cpu, target) => unsafe {
            prepare_switch(outgoing_fpu, outgoing_on_cpu, &target);
            context::switch_to_interrupt_context(&mut *current, stack_pointer);
            if interrupts_were_enabled {
                cpu::sti();
            }
        },
    }
}

pub(super) fn assert_switch_boundary_unlocked() {
    assert!(
        !SCHEDULER.is_held_by_current_cpu() && !PROCESSES.is_held_by_current_cpu(),
        "scheduler/process lock held by current CPU at switch or halt boundary"
    );
}
