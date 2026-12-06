//! Interrupt vectors handed out at run time, for MSI.
//!
//! ```text
//! 0x00..0x20  CPU exceptions
//! 0x20..0x30  legacy IRQs (timer, keyboard, COM1, ...) at the PIC offsets
//! 0x40..0x60  this allocator: one per MSI user          <- FIRST..FIRST+COUNT
//! 0xff        APIC spurious
//! ```
//!
//! Each vector has its own IDT stub. It marks interrupt context, calls the
//! registered handler with the vector, and sends the Local APIC EOI: MSI
//! goes straight to the Local APIC, never through the 8259 PIC. Handlers
//! are read with one atomic load, so the interrupt path takes no lock.
//! An interrupt on a vector nobody owns is counted as stray.

use crate::sync::IrqSpinMutex;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub const FIRST: u8 = 0x40;
pub const COUNT: usize = 32;

/// Dedicated SMP IPI vectors (above MSI range `0x40..0x60`, below spurious `0xFF`).
pub const IPI_RESCHEDULE: u8 = 0xF0;
pub const IPI_TLB_SHOOTDOWN: u8 = 0xF1;
pub const IPI_PANIC_HALT: u8 = 0xFE;

/// An interrupt handler; it gets the vector it was registered for.
pub type Handler = fn(u8);

/// The handler of each vector, as a function address (0: none).
static HANDLERS: [AtomicUsize; COUNT] = [const { AtomicUsize::new(0) }; COUNT];
/// Per-CPU interrupt counts for each dynamic vector (`[cpu_index][vector_slot]`).
static PER_CPU_COUNTS: [[AtomicU64; COUNT]; super::percpu::MAX_CPUS] =
    [const { [const { AtomicU64::new(0) }; COUNT] }; super::percpu::MAX_CPUS];
/// Logical CPU index currently targeted by each dynamic vector.
static TARGET_CPU: [AtomicUsize; COUNT] = [const { AtomicUsize::new(0) }; COUNT];
static STRAY: AtomicU64 = AtomicU64::new(0);
/// Who owns each vector; also what the allocator allocates from.
static OWNERS: IrqSpinMutex<[Option<&'static str>; COUNT]> = IrqSpinMutex::new([None; COUNT]);

/// A free vector for `handler`, or `None` if all are taken.
pub fn allocate(owner: &'static str, handler: Handler) -> Option<u8> {
    let mut owners = OWNERS.lock();
    let index = owners.iter().position(Option::is_none)?;
    owners[index] = Some(owner);
    for cpu_counts in &PER_CPU_COUNTS {
        cpu_counts[index].store(0, Ordering::Relaxed);
    }
    TARGET_CPU[index].store(0, Ordering::Relaxed);
    HANDLERS[index].store(handler as usize, Ordering::Release);
    Some(FIRST + index as u8)
}

/// Give a vector back. The device must no longer send it.
pub fn free(vector: u8) {
    let index = index_of(vector).expect("freeing a vector the allocator does not own");
    let mut owners = OWNERS.lock();
    assert!(owners[index].is_some(), "vector {vector:#x} freed twice");
    HANDLERS[index].store(0, Ordering::Release);
    TARGET_CPU[index].store(0, Ordering::Relaxed);
    owners[index] = None;
}

/// Record the logical CPU index currently targeted by `vector`.
pub fn set_target_cpu(vector: u8, cpu_index: usize) {
    if let Some(index) = index_of(vector) {
        TARGET_CPU[index].store(cpu_index, Ordering::Release);
    }
}

/// Logical CPU index currently targeted by `vector`, if owned.
pub fn target_cpu(vector: u8) -> Option<usize> {
    let index = index_of(vector)?;
    Some(TARGET_CPU[index].load(Ordering::Acquire))
}

/// Interrupt count delivered on logical CPU `cpu_index` for `vector`.
pub fn count_on_cpu(vector: u8, cpu_index: usize) -> u64 {
    let Some(index) = index_of(vector) else {
        return 0;
    };
    if cpu_index >= super::percpu::MAX_CPUS {
        return 0;
    }
    PER_CPU_COUNTS[cpu_index][index].load(Ordering::Relaxed)
}

/// Total interrupts delivered across all online CPUs for `vector`.
pub fn total_count(vector: u8) -> u64 {
    let Some(index) = index_of(vector) else {
        return 0;
    };
    let online = super::percpu::online_count().min(super::percpu::MAX_CPUS);
    let mut sum = 0u64;
    for cpu_counts in &PER_CPU_COUNTS[..online] {
        sum = sum.saturating_add(cpu_counts[index].load(Ordering::Relaxed));
    }
    sum
}

fn index_of(vector: u8) -> Option<usize> {
    let index = usize::from(vector.checked_sub(FIRST)?);
    (index < COUNT).then_some(index)
}

/// Interrupts on unowned vectors so far.
pub fn stray_count() -> u64 {
    STRAY.load(Ordering::Relaxed)
}

/// `(vector, owner, total_interrupts)` for each allocated vector.
pub fn snapshot() -> alloc::vec::Vec<(u8, &'static str, u64)> {
    let owners = *OWNERS.lock();
    let online = super::percpu::online_count().min(super::percpu::MAX_CPUS);
    owners
        .iter()
        .enumerate()
        .filter_map(|(index, owner)| {
            owner.map(|owner| {
                let mut total = 0u64;
                for cpu_counts in &PER_CPU_COUNTS[..online] {
                    total = total.saturating_add(cpu_counts[index].load(Ordering::Relaxed));
                }
                (FIRST + index as u8, owner, total)
            })
        })
        .collect()
}

/// `/proc/interrupts`: per-CPU counts (`CPU0 CPU1 ...`) per allocated vector,
/// plus the stray count.
#[cfg(feature = "procfs")]
pub fn proc_text() -> alloc::vec::Vec<u8> {
    use core::fmt::Write;
    let online = super::percpu::online_count().min(super::percpu::MAX_CPUS);
    let owners = *OWNERS.lock();
    let mut text = alloc::string::String::new();
    let _ = write!(text, "     ");
    for cpu in 0..online {
        let _ = write!(text, " {:>10}", alloc::format!("CPU{cpu}"));
    }
    let _ = writeln!(text);
    for (index, owner) in owners.iter().enumerate() {
        let Some(owner) = owner else { continue };
        let vector = FIRST + index as u8;
        let _ = write!(text, "{vector:#04x}:");
        for cpu_counts in &PER_CPU_COUNTS[..online] {
            let count = cpu_counts[index].load(Ordering::Relaxed);
            let _ = write!(text, " {count:>10}");
        }
        let target = TARGET_CPU[index].load(Ordering::Relaxed);
        let _ = writeln!(text, "  {owner} (cpu{target})");
    }
    let _ = writeln!(text, "stray: {}", stray_count());
    text.into_bytes()
}

pub(super) fn dispatch(vector: u8) {
    let Some(index) = index_of(vector) else {
        STRAY.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let _irq = super::irq::enter();
    match HANDLERS[index].load(Ordering::Acquire) {
        0 => {
            STRAY.fetch_add(1, Ordering::Relaxed);
        }
        address => {
            let cpu = super::percpu::cpu_index();
            if cpu < super::percpu::MAX_CPUS {
                PER_CPU_COUNTS[cpu][index].fetch_add(1, Ordering::Relaxed);
            }
            let handler: Handler = unsafe { core::mem::transmute::<usize, Handler>(address) };
            handler(vector);
        }
    }
    super::interrupt_controller::notify_end_of_interrupt(vector);
}

unsafe extern "C" {
    /// Assembly stub addresses for vectors `FIRST..FIRST + COUNT` (`0x40..=0x5F`),
    /// defined in `context/interrupt.asm` with uniform `swapgs` handling.
    #[link_name = "saeos_msi_stub_table"]
    pub static STUBS: [u64; COUNT];
}
