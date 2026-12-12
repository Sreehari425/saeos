//! Cross-CPU synchronous TLB shootdowns.
//!
//! Deadlock freedom:
//! 1. Single-CPU / local-only fast path: if `target_mask` contains no other
//!    online CPU, we only flush locally without taking `SHOOTDOWN_LOCK` or
//!    sending any IPI.
//! 2. `SHOOTDOWN_LOCK` is acquired by polling [`service_pending_if_any`] on
//!    contention (with `IF = 0`), and `IrqSpinMutex::lock` also polls
//!    [`service_pending_if_any`] when spinning with `IF = 0`, so two CPUs can
//!    never deadlock waiting on each other's shootdown acknowledgements.
//! 3. In [`service_pending_if_any`], the hardware flush (`invlpg` or `CR3`
//!    reload) always completes *before* clearing our bit in `pending_mask`
//!    (`Release`), guaranteeing the initiator cannot free or reuse a physical
//!    frame while any remote TLB entry still points to it.

use crate::mm::frame::{PAGE_SIZE, VirtAddr};
use crate::mm::paging;

pub fn shootdown_page(target_mask: u64, address: VirtAddr) {
    shootdown_range(target_mask, address, 1);
}

/// Invalidate contiguous pages with one synchronous request.
pub fn shootdown_range(target_mask: u64, base: VirtAddr, pages: usize) {
    if pages != 0 {
        shootdown(target_mask, Some(base), pages);
    }
}

pub fn shootdown_all(target_mask: u64) {
    shootdown(target_mask, None, 0);
}

#[cfg(feature = "smp")]
fn shootdown(target_mask: u64, base: Option<VirtAddr>, pages: usize) {
    imp::shootdown(target_mask, base, pages);
}

#[cfg(not(feature = "smp"))]
fn shootdown(target_mask: u64, base: Option<VirtAddr>, pages: usize) {
    if target_mask & 1 != 0 {
        flush(base, pages);
    }
}

fn flush(base: Option<VirtAddr>, pages: usize) {
    if let Some(base) = base {
        for page in 0..pages {
            paging::invalidate_page(VirtAddr(base.0 + page as u64 * PAGE_SIZE));
        }
    } else {
        paging::flush_current();
    }
}

#[cfg(feature = "smp")]
pub fn service_pending_if_any() {
    imp::service_pending_if_any();
}

#[cfg(not(feature = "smp"))]
pub fn service_pending_if_any() {}

#[cfg(feature = "smp")]
pub fn handle_ipi() {
    imp::service_pending_if_any();
}

#[cfg(not(feature = "smp"))]
pub fn handle_ipi() {}

#[cfg(feature = "smp")]
pub fn shootdown_count() -> u64 {
    imp::shootdown_count()
}

#[cfg(not(feature = "smp"))]
pub fn shootdown_count() -> u64 {
    0
}

#[cfg(feature = "smp")]
mod imp {
    use super::super::apic::lapic;
    use super::super::cpu;
    use super::super::percpu;
    use super::super::vectors;
    use super::flush;
    use crate::mm::frame::VirtAddr;
    use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    const FLUSH_ALL_SENTINEL: u64 = u64::MAX;

    static SHOOTDOWN_LOCK: AtomicBool = AtomicBool::new(false);
    static TARGET_VA: AtomicU64 = AtomicU64::new(FLUSH_ALL_SENTINEL);
    static TARGET_PAGES: AtomicUsize = AtomicUsize::new(0);
    static PENDING_MASK: AtomicU64 = AtomicU64::new(0);
    static SHOOTDOWN_COUNT: AtomicU64 = AtomicU64::new(0);

    pub fn shootdown_count() -> u64 {
        SHOOTDOWN_COUNT.load(Ordering::Relaxed)
    }

    pub fn shootdown(target_mask: u64, base: Option<VirtAddr>, pages: usize) {
        // Pin this execution to its current CPU before deciding which bit
        // is local. A preemption and migration here can otherwise make the
        // sender put its own bit in PENDING_MASK and wait for itself.
        let irq_was_enabled = cpu::interrupts_enabled();
        cpu::cli();
        let my_bit = 1u64 << percpu::cpu_index();

        // 1. Always perform the local invalidation if our CPU is in `target_mask`.
        if target_mask & my_bit != 0 {
            flush(base, pages);
        }

        // 2. Fast path: no remote online CPU needs a flush.
        let online = percpu::online_mask();
        if (target_mask & online & !my_bit) == 0 {
            if irq_was_enabled {
                cpu::sti();
            }
            return;
        }

        // 3. Acquire `SHOOTDOWN_LOCK` while servicing any incoming shootdown.
        while SHOOTDOWN_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            service_pending_locked_irqs_off();
            if crate::fatal::panicking() {
                if irq_was_enabled {
                    cpu::sti();
                }
                return;
            }
            core::hint::spin_loop();
        }

        // Re-read online mask under the lock in case a CPU just came online.
        let online = percpu::online_mask();
        let all_others = online & !my_bit;
        let others = target_mask & all_others;

        if others != 0 {
            let va_encoded = base.map_or(FLUSH_ALL_SENTINEL, |va| va.0);
            TARGET_VA.store(va_encoded, Ordering::Relaxed);
            TARGET_PAGES.store(pages, Ordering::Relaxed);
            PENDING_MASK.store(others, Ordering::Release);

            if others == all_others {
                lapic::send_fixed_ipi_others(vectors::IPI_TLB_SHOOTDOWN);
            } else {
                let mut mask = others;
                while mask != 0 {
                    let cpu_idx = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    if let Some(target) = percpu::by_index(cpu_idx) {
                        lapic::send_fixed_ipi(target.apic_id(), vectors::IPI_TLB_SHOOTDOWN);
                    } else {
                        PENDING_MASK.fetch_and(!(1u64 << cpu_idx), Ordering::AcqRel);
                    }
                }
            }

            while PENDING_MASK.load(Ordering::Acquire) != 0 {
                if crate::fatal::panicking() {
                    PENDING_MASK.store(0, Ordering::Release);
                    break;
                }
                core::hint::spin_loop();
            }

            SHOOTDOWN_COUNT.fetch_add(1, Ordering::Relaxed);
        }

        SHOOTDOWN_LOCK.store(false, Ordering::Release);
        if irq_was_enabled {
            cpu::sti();
        }
    }

    /// Service any pending shootdown for the current CPU. Safe to call with
    /// interrupts either enabled or disabled (e.g. from `IPI_TLB_SHOOTDOWN` or
    /// spinlock backoff loops).
    #[inline]
    pub fn service_pending_if_any() {
        let my_bit = 1u64 << percpu::cpu_index();
        if PENDING_MASK.load(Ordering::Acquire) & my_bit == 0 {
            return;
        }
        let irq_was_enabled = cpu::interrupts_enabled();
        cpu::cli();
        service_pending_locked_irqs_off();
        if irq_was_enabled {
            cpu::sti();
        }
    }

    #[inline]
    fn service_pending_locked_irqs_off() {
        let my_bit = 1u64 << percpu::cpu_index();
        if PENDING_MASK.load(Ordering::Acquire) & my_bit == 0 {
            return;
        }
        let va = TARGET_VA.load(Ordering::Relaxed);
        let pages = TARGET_PAGES.load(Ordering::Relaxed);
        flush((va != FLUSH_ALL_SENTINEL).then_some(VirtAddr(va)), pages);
        // Release ordering ensures the flush finishes before the initiator can
        // observe `PENDING_MASK == 0` and reclaim or reuse the frame.
        PENDING_MASK.fetch_and(!my_bit, Ordering::Release);
    }
}
