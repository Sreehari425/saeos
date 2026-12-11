use super::{
    AddressSpaceId, BlockReason, EevdfEntity, ExitStatus, FpuState, KernelStack, Nanos, ProcessId,
    ResumeKind, StackStorage, SwitchTarget, TaskEntry, TaskId, TaskState, VirtualTime,
    VoluntaryContext,
};
use core::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchedulerError {
    UnknownTask,
    InvalidTransition,
    AlreadyQueued,
    NotBlocked,
    CannotReapCurrent,
    InvalidAddressSpace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskSnapshot {
    pub task_id: TaskId,
    pub name: &'static str,
    pub process_id: Option<ProcessId>,
    pub state: TaskState,
    pub virtual_runtime: VirtualTime,
    pub virtual_deadline: VirtualTime,
    pub exec_runtime: Nanos,
    pub nice: i8,
    pub address_space: Option<AddressSpaceId>,
    pub is_idle: bool,
    pub resume_kind: ResumeKind,
    pub block_reason: Option<BlockReason>,
    pub exit_status: Option<ExitStatus>,
    pub enqueue_time: Nanos,
    pub eligible: bool,
    pub lag: VirtualTime,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SchedulerStats {
    pub context_switches: u64,
    pub timer_preemptions: u64,
    pub voluntary_yields: u64,
    pub tasks_woken: u64,
    pub tasks_reaped: u64,
    /// Timer ticks on which the idle task (or no task) held the CPU.
    pub idle_ticks: u64,
}

pub struct TaskControlBlock {
    pub task_id: TaskId,
    pub process_id: Option<ProcessId>,
    pub(super) state: TaskState,
    pub block_reason: Option<BlockReason>,
    pub exit_status: Option<ExitStatus>,
    pub wait_link: Option<u64>,
    pub cpu_context: VoluntaryContext,
    /// Points at the saved register frame on this task's kernel stack.
    pub interrupt_stack_pointer: u64,
    pub resume_kind: ResumeKind,
    pub kernel_stack: KernelStack,
    pub stack_storage: Option<StackStorage>,
    pub entry: Option<TaskEntry>,
    pub address_space: Option<AddressSpaceId>,
    pub scheduler_entity: EevdfEntity,
    /// Time up to which this task's CPU use has been charged.
    pub dispatched_at: Nanos,
    /// When the task was last dispatched (round-robin slices).
    pub slice_start: Nanos,
    pub is_idle: bool,
    pub name: &'static str,
    /// x87/SSE registers while the task is not running.
    pub fpu: FpuState,
    /// User thread-pointer register (FS base, set with `arch_prctl`).
    pub fs_base: u64,
    /// User address registered by `CLONE_CHILD_CLEARTID` or `set_tid_address`;
    /// zeroed and futex-woken on thread exit.
    pub clear_child_tid: Option<u64>,
    /// Per-thread blocked signal bitmask (`rt_sigprocmask`).
    pub signal_mask: u64,
    /// The mask restored when a temporary pselect mask leaves the kernel.
    #[cfg(not(host_model))]
    pub(crate) saved_wait_mask: Option<u64>,
    /// Per-thread directed pending signals (`tgkill`).
    pub pending_signals: u64,
    /// Saved signal delivery frames belonging strictly to this thread.
    #[cfg(not(host_model))]
    pub(crate) signal_frames: alloc::vec::Vec<crate::process::SavedSignal>,
    /// True while a CPU is actively executing on this task's kernel stack.
    /// Set under `SCHEDULER.lock()` when dispatched and cleared by assembly
    /// `finish_task_switch` immediately after `mov rsp, next_rsp`.
    pub on_cpu: AtomicBool,
    /// Last logical CPU index that ran this task.
    pub last_cpu: usize,
}

impl TaskControlBlock {
    pub fn cpu_time_ns(&self, now: Nanos) -> Nanos {
        let running = if self.state == TaskState::Running {
            now.saturating_sub(self.dispatched_at)
        } else {
            0
        };
        self.scheduler_entity.exec_runtime.saturating_add(running)
    }
}

impl TaskControlBlock {
    pub fn new(task_id: TaskId, kernel_stack: KernelStack, name: &'static str) -> Self {
        Self {
            task_id,
            process_id: None,
            state: TaskState::New,
            block_reason: None,
            exit_status: None,
            wait_link: None,
            cpu_context: VoluntaryContext::ZERO,
            interrupt_stack_pointer: 0,
            resume_kind: ResumeKind::Voluntary,
            kernel_stack,
            stack_storage: None,
            entry: None,
            address_space: None,
            scheduler_entity: EevdfEntity::default(),
            dispatched_at: 0,
            slice_start: 0,
            is_idle: false,
            name,
            fpu: FpuState::INITIAL,
            fs_base: 0,
            clear_child_tid: None,
            signal_mask: 0,
            #[cfg(not(host_model))]
            saved_wait_mask: None,
            pending_signals: 0,
            #[cfg(not(host_model))]
            signal_frames: alloc::vec::Vec::new(),
            on_cpu: AtomicBool::new(false),
            last_cpu: 0,
        }
    }

    /// Pointer to this task's `on_cpu` flag, stored in `PerCpu.pending_on_cpu_release`
    /// (`gs:[24]`) so assembly `finish_task_switch` can clear it after switching stacks.
    #[inline]
    pub fn on_cpu_ptr(&self) -> *const AtomicBool {
        &self.on_cpu as *const AtomicBool
    }

    /// What the CPU must load to run this task (see [`SwitchTarget`]).
    pub fn switch_target(&self) -> SwitchTarget {
        SwitchTarget {
            address_space: self.address_space,
            kernel_stack_top: self.kernel_stack.top,
            fpu: &self.fpu,
            fs_base: self.fs_base,
        }
    }

    #[inline]
    pub fn state(&self) -> TaskState {
        self.state
    }

    pub(super) fn transition(&mut self, next: TaskState) -> Result<(), SchedulerError> {
        if !self.state.can_transition(next) {
            return Err(SchedulerError::InvalidTransition);
        }
        self.state = next;
        Ok(())
    }
}
