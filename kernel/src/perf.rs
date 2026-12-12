//! Opt-in counters for process benchmarks on test kernels.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

static ENABLED: AtomicBool = AtomicBool::new(false);
static SHOOTDOWNS_AT_START: AtomicU64 = AtomicU64::new(0);

pub struct Counter(AtomicU64);

impl Counter {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    pub fn add(&self, value: u64) {
        if ENABLED.load(Relaxed) {
            self.0.fetch_add(value, Relaxed);
        }
    }

    #[cfg(feature = "user-test")]
    fn get(&self) -> u64 {
        self.0.load(Relaxed)
    }
}

pub static EXEC_NS: Counter = Counter::new();
pub static EXEC_COUNT: Counter = Counter::new();
pub static EXEC_BYTES: Counter = Counter::new();
pub static EXEC_FRAMES: Counter = Counter::new();
pub static FAULTS: Counter = Counter::new();
pub static HITS: Counter = Counter::new();
pub static MISSES: Counter = Counter::new();
pub static EVICTIONS: Counter = Counter::new();
/// Current cache occupancy, including entries inserted before measurement.
pub static RESIDENT: AtomicU64 = AtomicU64::new(0);

/// Time one invocation of the exec preparer, including failed attempts.
pub struct ExecTimer(Option<u64>);

impl ExecTimer {
    pub fn start() -> Self {
        Self(ENABLED.load(Relaxed).then(crate::time::now_ns))
    }
}

impl Drop for ExecTimer {
    fn drop(&mut self) {
        if let Some(start) = self.0 {
            EXEC_COUNT.add(1);
            EXEC_NS.add(crate::time::now_ns().saturating_sub(start));
        }
    }
}

pub fn enable() {
    SHOOTDOWNS_AT_START.store(crate::arch::x86_64::tlb::shootdown_count(), Relaxed);
    ENABLED.store(true, Relaxed);
}

#[cfg(feature = "user-test")]
pub fn report() {
    if !ENABLED.load(Relaxed) {
        return;
    }
    let shootdowns = crate::arch::x86_64::tlb::shootdown_count()
        .saturating_sub(SHOOTDOWNS_AT_START.load(Relaxed));
    crate::serial_println!(
        "process-perf: exec_count={} exec_ns={} exec_bytes={} exec_frames={} faults={} hits={} misses={} evictions={} resident={} shootdowns={}",
        EXEC_COUNT.get(),
        EXEC_NS.get(),
        EXEC_BYTES.get(),
        EXEC_FRAMES.get(),
        FAULTS.get(),
        HITS.get(),
        MISSES.get(),
        EVICTIONS.get(),
        RESIDENT.load(Relaxed),
        shootdowns,
    );
}
