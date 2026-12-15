//! Per-CPU state accessed via `IA32_GS_BASE` (`gs:[0]`).
//!
//! In Ring 0 (outside the tiny entry/exit `swapgs` window), `IA32_GS_BASE`
//! always points to the current CPU's [`PerCpu`] record and
//! `IA32_KERNEL_GS_BASE` holds the user GS base (`0`). In Ring 3 the two are
//! swapped so Ring 3 can never observe the kernel pointer.

use super::cpu;
use super::gdt::TaskStateSegment;
use core::cell::UnsafeCell;
use core::mem::offset_of;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Maximum logical CPUs supported (fits in a single `u64` CPU bitmask).
pub const MAX_CPUS: usize = 64;

/// Number of 64-bit GDT slots per CPU (null, kcode, kdata, udata, ucode, 2-slot TSS).
pub const GDT_ENTRIES: usize = 7;

/// Per-CPU control block.
///
/// The first four fields have fixed offsets referenced directly from assembly
/// (`syscall.rs`, `interrupt.asm`, `switch.asm`) via `gs:[offset]`.
#[repr(C, align(64))]
pub struct PerCpu {
    /// Offset 0: self-pointer read via `mov rax, gs:[0]`.
    self_ptr: AtomicU64,
    /// Offset 8: top of the current task's kernel stack (`TSS.rsp0` mirror),
    /// loaded by `saeos_syscall_entry` (`mov rsp, gs:[8]`).
    pub kernel_stack_top: AtomicU64,
    /// Offset 16: temporary slot where `saeos_syscall_entry` parks the user
    /// RSP while switching stacks with `IF = 0`.
    pub user_rsp_scratch: AtomicU64,
    /// Offset 24: `*const AtomicBool` (`TCB.on_cpu`) cleared by
    /// `finish_task_switch` immediately after switching off the outgoing stack.
    pub pending_on_cpu_release: AtomicU64,
    /// Offset 32: dense logical CPU index (`0` = BSP, `1..N` = APs).
    pub cpu_index: u32,
    /// Offset 36: hardware Local APIC / x2APIC ID for this CPU.
    pub apic_id: AtomicU32,
    /// Hardware interrupt nesting depth on this CPU (`irq::in_interrupt`).
    pub irq_depth: AtomicUsize,
    /// Active `AddressSpaceId` on this CPU (`u64::MAX` = shared kernel root).
    pub active_address_space: AtomicU64,
    /// Explicit reschedule request pending for this CPU.
    pub need_reschedule: AtomicBool,
    /// Set once this CPU has finished architecture bring-up.
    pub online: AtomicBool,
    /// Local timer ticks observed on this CPU (diagnostics / `/proc/cpuinfo`).
    pub timer_ticks: AtomicU64,
    /// Per-CPU Global Descriptor Table.
    pub gdt: UnsafeCell<[u64; GDT_ENTRIES]>,
    /// Per-CPU Task State Segment (`rsp0` + per-CPU IST stacks).
    pub tss: UnsafeCell<TaskStateSegment>,
}

// SAFETY: `gdt` and `tss` are exclusively mutated by the owning CPU (with
// interrupts disabled during `set_kernel_stack` / bring-up); all cross-CPU
// fields are atomic.
unsafe impl Sync for PerCpu {}

const _: () = {
    assert!(offset_of!(PerCpu, self_ptr) == 0);
    assert!(offset_of!(PerCpu, kernel_stack_top) == 8);
    assert!(offset_of!(PerCpu, user_rsp_scratch) == 16);
    assert!(offset_of!(PerCpu, pending_on_cpu_release) == 24);
    assert!(offset_of!(PerCpu, cpu_index) == 32);
};

impl PerCpu {
    pub const fn new(cpu_index: u32, apic_id: u32) -> Self {
        Self {
            self_ptr: AtomicU64::new(0),
            kernel_stack_top: AtomicU64::new(0),
            user_rsp_scratch: AtomicU64::new(0),
            pending_on_cpu_release: AtomicU64::new(0),
            cpu_index,
            apic_id: AtomicU32::new(apic_id),
            irq_depth: AtomicUsize::new(0),
            active_address_space: AtomicU64::new(u64::MAX),
            need_reschedule: AtomicBool::new(false),
            online: AtomicBool::new(false),
            timer_ticks: AtomicU64::new(0),
            gdt: UnsafeCell::new([0; GDT_ENTRIES]),
            tss: UnsafeCell::new(TaskStateSegment::new()),
        }
    }

    /// Initialize `self_ptr` to this struct's stable address. Must be called
    /// once the [`PerCpu`] is at its permanent memory location.
    pub fn bind_self_ptr(&self) -> u64 {
        let addr = self as *const Self as u64;
        self.self_ptr.store(addr, Ordering::Release);
        addr
    }

    pub fn self_address(&self) -> u64 {
        self.self_ptr.load(Ordering::Acquire)
    }

    pub fn set_apic_id(&self, id: u32) {
        self.apic_id.store(id, Ordering::Release);
    }

    pub fn apic_id(&self) -> u32 {
        self.apic_id.load(Ordering::Acquire)
    }
}

/// Static per-CPU block for the Bootstrap Processor (CPU 0).
static BSP_PERCPU: PerCpu = PerCpu::new(0, 0);

/// Table of registered per-CPU pointers indexed by `cpu_index`.
static CPUS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Set once the BSP has installed `IA32_GS_BASE`. Before that, [`current`]
/// falls back safely to [`BSP_PERCPU`].
static GS_READY: AtomicBool = AtomicBool::new(false);

static ONLINE_COUNT: AtomicUsize = AtomicUsize::new(1);
static ONLINE_MASK: AtomicU64 = AtomicU64::new(1);

/// Return the static BSP [`PerCpu`] block (used during early BSP GDT setup).
pub fn bsp() -> &'static PerCpu {
    &BSP_PERCPU
}

/// Bind `IA32_GS_BASE` on the BSP after `gdt::init()` has loaded segment
/// registers (loading `gs = 0` clears `IA32_GS_BASE`, so this MUST run after).
pub fn install_bsp_gs() {
    let addr = BSP_PERCPU.bind_self_ptr();
    CPUS[0].store(addr, Ordering::Release);
    BSP_PERCPU.online.store(true, Ordering::Release);
    cpu::set_gs_base(addr);
    cpu::set_kernel_gs_base(0);
    cpu::set_tsc_aux(0);
    GS_READY.store(true, Ordering::Release);
}

/// Register a newly allocated AP [`PerCpu`] block in the global table before
/// bringing that AP online.
pub fn register_ap(percpu: &'static PerCpu) {
    let idx = percpu.cpu_index as usize;
    assert!(idx > 0 && idx < MAX_CPUS, "invalid AP cpu_index {idx}");
    let addr = percpu.bind_self_ptr();
    CPUS[idx].store(addr, Ordering::Release);
}

/// Bind `IA32_GS_BASE` on an Application Processor after its GDT is loaded.
pub fn install_ap_gs(percpu: &'static PerCpu) {
    let addr = percpu.bind_self_ptr();
    cpu::set_gs_base(addr);
    cpu::set_kernel_gs_base(0);
    cpu::set_tsc_aux(percpu.cpu_index);
}

/// Mark the current AP as online and publish its bit in `ONLINE_MASK`.
pub fn mark_online(percpu: &'static PerCpu) {
    if !percpu.online.swap(true, Ordering::AcqRel) {
        ONLINE_MASK.fetch_or(1u64 << percpu.cpu_index, Ordering::AcqRel);
        ONLINE_COUNT.fetch_add(1, Ordering::AcqRel);
    }
}

/// Return the current CPU's [`PerCpu`] block.
#[inline]
pub fn current() -> &'static PerCpu {
    if !GS_READY.load(Ordering::Acquire) {
        return &BSP_PERCPU;
    }
    let ptr: u64;
    unsafe {
        core::arch::asm!(
            "mov {}, gs:[0]",
            out(reg) ptr,
            options(readonly, nostack, preserves_flags)
        );
    }
    debug_assert!(ptr != 0, "percpu: IA32_GS_BASE is null in Ring 0");
    unsafe { &*(ptr as *const PerCpu) }
}

/// Read the nesting depth in one instruction. A preemptible caller could
/// migrate between current() and a separate load and observe another CPU's IRQ.
#[inline]
pub(super) fn irq_depth() -> usize {
    if !GS_READY.load(Ordering::Acquire) {
        return BSP_PERCPU.irq_depth.load(Ordering::Relaxed);
    }
    let depth: usize;
    // SAFETY: kernel GS points to this CPU's PerCpu, and an aligned
    // machine-word load implements a relaxed atomic read on x86_64.
    unsafe {
        core::arch::asm!(
            "mov {}, gs:[{}]",
            out(reg) depth,
            const offset_of!(PerCpu, irq_depth),
            options(readonly, nostack, preserves_flags)
        );
    }
    depth
}

/// Dense logical index of the running CPU (`0` = BSP).
#[inline]
pub fn cpu_index() -> usize {
    current().cpu_index as usize
}

/// Whether the calling code is executing on the Bootstrap Processor (CPU 0).
#[inline]
pub fn is_bsp() -> bool {
    cpu_index() == 0
}

/// Number of CPUs currently online (`>= 1`).
#[inline]
pub fn online_count() -> usize {
    ONLINE_COUNT.load(Ordering::Acquire)
}

/// Bitmask of online CPUs (bit `i` = CPU `i` online).
#[inline]
pub fn online_mask() -> u64 {
    ONLINE_MASK.load(Ordering::Acquire)
}

/// Look up a registered CPU by its logical index.
pub fn by_index(index: usize) -> Option<&'static PerCpu> {
    if index >= MAX_CPUS {
        return None;
    }
    let ptr = CPUS[index].load(Ordering::Acquire);
    (ptr != 0).then(|| unsafe { &*(ptr as *const PerCpu) })
}
