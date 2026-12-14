//! Kernel-injected ELF64 vDSO (`[vvar]` + `[vdso]`).
//!
//! At boot, [`init`] allocates pinned physical frames for the read-only `[vvar]`
//! data page and the read-execute `[vdso]` ELF64 image (compiled by `build.rs`),
//! populates the initial [`VvarData`] snapshot under a seqlock, and records the
//! frames so [`crate::exec::prepare_as`] maps the exact same physical pages into
//! every user process.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};

use crate::mm::paging::phys_to_virt;
use crate::mm::{PhysAddr, PhysFrame, frame};
use crate::sync::IrqSpinMutex;
use saeos_vdso_abi::{
    CLOCK_MODE_SYSCALL, CLOCK_MODE_TICKS, CLOCK_MODE_TSC, VVAR_FLAG_RDTSCP, VVAR_FLAG_REALTIME,
    VVAR_VERSION, VvarData,
};

/// Maximum number of 4 KiB pages the embedded vDSO ELF image may occupy.
pub const VDSO_MAX_PAGES: usize = 2;

const PAGE_SIZE: usize = 4096;

static VDSO_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vdso.so"));

static VVAR_FRAME: AtomicU64 = AtomicU64::new(0);
static VDSO_FRAMES: [AtomicU64; VDSO_MAX_PAGES] = [const { AtomicU64::new(0) }; VDSO_MAX_PAGES];
static VDSO_PAGE_COUNT: AtomicUsize = AtomicUsize::new(0);
static ONLINE_CPUS: AtomicUsize = AtomicUsize::new(1);
static VVAR_LOCK: IrqSpinMutex<()> = IrqSpinMutex::new(());

/// Pinned physical frames backing `[vvar]` (1 page) and `[vdso]` (`pages` pages).
#[derive(Clone, Copy)]
pub struct VdsoMapping {
    pub vvar: PhysFrame,
    pub vdso: [PhysFrame; VDSO_MAX_PAGES],
    pub pages: usize,
}

impl VdsoMapping {
    pub fn vdso_frames(&self) -> &[PhysFrame] {
        &self.vdso[..self.pages]
    }
}

/// Allocate and populate the global `[vvar]` and `[vdso]` frames.
///
/// Must be called after `mm::init_late`, `time::init`, and `smp::init` so
/// physical frame allocation, calibrated TSC parameters, and `online_cpus` are
/// all ready before PID 1 starts.
pub fn init(online_cpus: usize) {
    if VDSO_PAGE_COUNT.load(Ordering::Acquire) != 0 {
        return;
    }

    ONLINE_CPUS.store(online_cpus.max(1), Ordering::Release);

    let pages = VDSO_ELF.len().div_ceil(PAGE_SIZE);
    assert!(
        (1..=VDSO_MAX_PAGES).contains(&pages),
        "vDSO ELF size {} exceeds {} pages",
        VDSO_ELF.len(),
        VDSO_MAX_PAGES
    );

    let vvar_frame = frame::alloc_frame_zeroed().expect("vDSO: out of frames for [vvar]");
    for (page_idx, slot) in VDSO_FRAMES.iter().enumerate().take(pages) {
        let vdso_frame = frame::alloc_frame_zeroed().expect("vDSO: out of frames for [vdso]");
        let start = page_idx * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(VDSO_ELF.len());
        let dst =
            unsafe { &mut *(phys_to_virt(PhysAddr(vdso_frame.0)).0 as *mut [u8; PAGE_SIZE]) };
        dst[..end - start].copy_from_slice(&VDSO_ELF[start..end]);
        slot.store(vdso_frame.0, Ordering::Release);
    }

    VVAR_FRAME.store(vvar_frame.0, Ordering::Release);
    VDSO_PAGE_COUNT.store(pages, Ordering::Release);

    // Eagerly seed BOOT_EPOCH_NS from RTC if available so CLOCK_REALTIME works
    // in userspace without an initial fallback syscall.
    let _ = crate::time::realtime_ns();
    sync_timekeeping();
    update_ticks_ns(crate::time::ticks_ns());
}

/// Return the global `[vvar]` and `[vdso]` physical frames once initialized.
pub fn mapping() -> Option<VdsoMapping> {
    let pages = VDSO_PAGE_COUNT.load(Ordering::Acquire);
    if pages == 0 {
        return None;
    }
    let vvar = PhysFrame(VVAR_FRAME.load(Ordering::Acquire));
    let mut vdso = [PhysFrame(0); VDSO_MAX_PAGES];
    for (slot, atom) in vdso.iter_mut().zip(&VDSO_FRAMES).take(pages) {
        *slot = PhysFrame(atom.load(Ordering::Acquire));
    }
    Some(VdsoMapping { vvar, vdso, pages })
}

/// Human-readable active vDSO clock mode for boot logging.
pub fn mode_name() -> &'static str {
    let Some(data) = vvar_ptr() else {
        return "disabled";
    };
    let mode = unsafe { (*data).clock_mode };
    match mode {
        CLOCK_MODE_TSC => "tsc",
        CLOCK_MODE_TICKS => "ticks",
        _ => "syscall",
    }
}

fn vvar_ptr() -> Option<*mut VvarData> {
    let phys = VVAR_FRAME.load(Ordering::Acquire);
    if phys == 0 {
        return None;
    }
    Some(phys_to_virt(PhysAddr(phys)).0 as *mut VvarData)
}

/// Publish current kernel timekeeping parameters into `[vvar]` under the seqlock.
pub fn sync_timekeeping() {
    let Some(ptr) = vvar_ptr() else {
        return;
    };
    let _guard = VVAR_LOCK.lock();

    let _online_cpus = ONLINE_CPUS.load(Ordering::Acquire);
    #[cfg(feature = "tsc")]
    let (tsc_usable, tsc_mult, tsc_shift) = {
        // Mirror the kernel's `time::now_ns()` clock source so alternating
        // syscall and vDSO reads always use the exact same underlying clock.
        let usable = crate::time::use_tsc();
        let (mult, shift) = crate::time::tsc::mult_shift();
        (usable && mult != 0, mult, shift)
    };
    #[cfg(not(feature = "tsc"))]
    let (tsc_usable, tsc_mult, tsc_shift) = (false, 0u64, saeos_vdso_abi::TSC_SHIFT);

    let clock_mode = if tsc_usable {
        CLOCK_MODE_TSC
    } else if cfg!(any(feature = "pit", feature = "apic-timer")) {
        CLOCK_MODE_TICKS
    } else {
        CLOCK_MODE_SYSCALL
    };

    let boot_epoch_ns = crate::time::boot_epoch_ns();
    let mut flags = 0u32;
    if crate::arch::x86_64::cpu::has_rdtscp() {
        flags |= VVAR_FLAG_RDTSCP;
    }
    if boot_epoch_ns != 0 {
        flags |= VVAR_FLAG_REALTIME;
    }

    unsafe {
        let data = &mut *ptr;
        let seq = data.seq.load(Ordering::Relaxed);
        data.seq.store(seq.wrapping_add(1), Ordering::Release);
        fence(Ordering::SeqCst);

        data.version = VVAR_VERSION;
        data.clock_mode = clock_mode;
        data.flags = flags;
        data.tsc_base = crate::time::tsc_base();
        data.tsc_mult = tsc_mult;
        data.tsc_shift = tsc_shift;
        data._pad0 = 0;
        data.boot_epoch_ns = boot_epoch_ns;

        fence(Ordering::Release);
        data.seq.store(seq.wrapping_add(2), Ordering::Release);
    }
}

/// Lock-free update of tick-resolution monotonic nanoseconds, called from the
/// timer interrupt handler.
#[inline]
pub fn update_ticks_ns(ns: u64) {
    let phys = VVAR_FRAME.load(Ordering::Acquire);
    if phys != 0 {
        let data = unsafe { &*(phys_to_virt(PhysAddr(phys)).0 as *const VvarData) };
        data.ticks_ns.store(ns, Ordering::Release);
    }
}
