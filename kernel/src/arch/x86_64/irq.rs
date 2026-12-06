//! Per-CPU interrupt-context tracking.
//!
//! Hardware interrupt handlers hold an [`IrqGuard`] for their duration. Code
//! that must never run in interrupt context (heap allocation, anything that
//! may block) checks [`in_interrupt`].

use super::percpu;
use core::sync::atomic::Ordering;

/// Marks the current CPU as handling a hardware interrupt until dropped.
pub struct IrqGuard(());

pub fn enter() -> IrqGuard {
    percpu::current().irq_depth.fetch_add(1, Ordering::Relaxed);
    IrqGuard(())
}

impl Drop for IrqGuard {
    fn drop(&mut self) {
        percpu::current().irq_depth.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn in_interrupt() -> bool {
    percpu::current().irq_depth.load(Ordering::Relaxed) != 0
}
