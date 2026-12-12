//! SMP runtime verification for `boot-test`.

use crate::arch::x86_64::{percpu, tlb};
use crate::sync::IrqSpinMutex;
use crate::task::{ExitStatus, WaitQueue};
use crate::{cmdline, mm, scheduler, serial_println, time};
use alloc::alloc::{Layout, alloc, dealloc};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const BARRIER_TIMEOUT_MS: u64 = 5_000;
const STORM_ROUNDS: usize = 100;
const STORM_WAIT_ID: u64 = 9901;
const STORM_ACK_WAIT_ID: u64 = 9902;

static BARRIER_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static BARRIER_PEAK: AtomicUsize = AtomicUsize::new(0);
static BARRIER_DONE: AtomicUsize = AtomicUsize::new(0);
static BARRIER_CPU_MASK: AtomicU64 = AtomicU64::new(0);
static BARRIER_RELEASE: AtomicBool = AtomicBool::new(false);

static STORM_WAIT: IrqSpinMutex<WaitQueue> = IrqSpinMutex::new(WaitQueue::new(STORM_WAIT_ID));
static STORM_ACK_WAIT: IrqSpinMutex<WaitQueue> =
    IrqSpinMutex::new(WaitQueue::new(STORM_ACK_WAIT_ID));
static STORM_SEQ: AtomicUsize = AtomicUsize::new(0);
static STORM_ACK: AtomicUsize = AtomicUsize::new(0);

fn barrier_worker() -> ! {
    let active = BARRIER_ACTIVE.fetch_add(1, Ordering::AcqRel) + 1;
    BARRIER_CPU_MASK.fetch_or(1u64 << percpu::cpu_index(), Ordering::AcqRel);
    BARRIER_PEAK.fetch_max(active, Ordering::AcqRel);

    let deadline = time::ticks().saturating_add(BARRIER_TIMEOUT_MS);
    while !BARRIER_RELEASE.load(Ordering::Acquire) && time::ticks() < deadline {
        BARRIER_CPU_MASK.fetch_or(1u64 << percpu::cpu_index(), Ordering::AcqRel);
        if BARRIER_PEAK.load(Ordering::Acquire) >= 2 {
            BARRIER_RELEASE.store(true, Ordering::Release);
            break;
        }
        core::hint::spin_loop();
    }

    BARRIER_ACTIVE.fetch_sub(1, Ordering::AcqRel);
    BARRIER_DONE.fetch_add(1, Ordering::AcqRel);
    scheduler::exit(ExitStatus(0))
}

fn storm_producer() -> ! {
    for round in 1..=STORM_ROUNDS {
        STORM_SEQ.store(round, Ordering::Release);
        scheduler::wake_one(&STORM_WAIT);
        scheduler::wait_event(&STORM_ACK_WAIT, || {
            STORM_ACK.load(Ordering::Acquire) >= round
        });
    }
    scheduler::exit(ExitStatus(0))
}

pub fn smp_test() -> bool {
    let online = percpu::online_count();
    let expected = cmdline::params()
        .get("saeos.test.smp")
        .and_then(|s| s.parse::<usize>().ok());

    let count_ok = match expected {
        Some(want) => online == want,
        None => online >= 1,
    };
    if !count_ok {
        serial_println!(
            "boot-test: smp expected {:?} CPU(s), found {}",
            expected,
            online
        );
        return false;
    }

    // Give AP local timers a few milliseconds to tick.
    scheduler::sleep_ms(15);

    let mask = percpu::online_mask();
    let expected_mask = if online >= 64 {
        u64::MAX
    } else {
        (1u64 << online) - 1
    };
    let mut apic_ids = [u32::MAX; percpu::MAX_CPUS];
    let mut distinct_apics = true;
    let mut all_ticking = true;
    for idx in 0..online {
        let Some(cpu) = percpu::by_index(idx) else {
            serial_println!("boot-test: smp missing PerCpu slot {}", idx);
            return false;
        };
        let apic = cpu.apic_id();
        if apic_ids[..idx].contains(&apic) {
            distinct_apics = false;
        }
        apic_ids[idx] = apic;
        if cpu.timer_ticks.load(Ordering::Relaxed) == 0 {
            all_ticking = false;
        }
    }

    let proc_ok = check_proc_cpuinfo(online);

    if online <= 1 {
        let ok = mask == expected_mask && distinct_apics && all_ticking && proc_ok;
        serial_println!(
            "boot-test: smp cpus={} online_mask={:#x} proc={} -> {}",
            online,
            mask,
            proc_ok,
            if ok { "pass" } else { "FAIL" }
        );
        return ok;
    }

    // 1. Parallel execution proof across >= 2 physical/virtual CPUs simultaneously.
    BARRIER_ACTIVE.store(0, Ordering::Release);
    BARRIER_PEAK.store(0, Ordering::Release);
    BARRIER_DONE.store(0, Ordering::Release);
    BARRIER_CPU_MASK.store(0, Ordering::Release);
    BARRIER_RELEASE.store(false, Ordering::Release);

    for _ in 0..online {
        scheduler::spawn_kernel_task(barrier_worker, "smp-barrier");
    }

    let deadline = time::ticks().saturating_add(BARRIER_TIMEOUT_MS);
    while BARRIER_DONE.load(Ordering::Acquire) < online && time::ticks() < deadline {
        scheduler::sleep_ms(5);
    }
    let parallel_peak = BARRIER_PEAK.load(Ordering::Acquire);
    let cpus_seen = BARRIER_CPU_MASK.load(Ordering::Acquire);
    let parallel_ok = BARRIER_DONE.load(Ordering::Acquire) == online
        && parallel_peak >= 2
        && cpus_seen.count_ones() >= 2;

    // 2. Cross-CPU WaitQueue wakeup storm (detects any lost wakeup).
    STORM_SEQ.store(0, Ordering::Release);
    STORM_ACK.store(0, Ordering::Release);
    scheduler::spawn_kernel_task(storm_producer, "smp-storm");

    let mut storm_ok = true;
    for round in 1..=STORM_ROUNDS {
        scheduler::wait_event(&STORM_WAIT, || STORM_SEQ.load(Ordering::Acquire) >= round);
        STORM_ACK.store(round, Ordering::Release);
        scheduler::wake_one(&STORM_ACK_WAIT);
    }
    if STORM_SEQ.load(Ordering::Acquire) != STORM_ROUNDS {
        storm_ok = false;
    }

    // 3. Cross-CPU TLB shootdown stress + exact frame reclamation.
    // Let workers exit and get reaped before snapshotting free frames.
    let frames_before = super::user::settled_free_frames();
    let shootdowns_before = tlb::shootdown_count();
    for _ in 0..4 {
        let Ok(stack) = mm::kvm::KernelStackAllocation::new() else {
            serial_println!("boot-test: smp failed to allocate test kernel stack");
            return false;
        };
        // Dropping `KernelStackAllocation` unmaps all 16 pages with synchronous
        // cross-CPU TLB shootdowns and frees their frames.
        drop(stack);
    }
    let shootdowns_delta = tlb::shootdown_count().saturating_sub(shootdowns_before);
    let frames_after = mm::frame::stats().free_frames;
    let tlb_ok = shootdowns_delta >= 64 && frames_before == frames_after;
    let heap_tlb_ok = page_heap_shootdowns();

    let ok = mask == expected_mask
        && distinct_apics
        && all_ticking
        && proc_ok
        && parallel_ok
        && storm_ok
        && tlb_ok
        && heap_tlb_ok;

    serial_println!(
        "boot-test: smp cpus={} online_mask={:#x} apics={} ticks={} proc={} parallel_peak={} cpus_seen={:#x} storm={} shootdowns={} frames {}->{}",
        online,
        mask,
        distinct_apics,
        all_ticking,
        proc_ok,
        parallel_peak,
        cpus_seen,
        STORM_ROUNDS,
        shootdowns_delta,
        frames_before,
        frames_after
    );
    ok
}

fn page_heap_shootdowns() -> bool {
    let exercise = |pages| {
        let page_size = mm::frame::PAGE_SIZE as usize;
        let layout = Layout::from_size_align(pages * page_size, page_size).unwrap();
        let ptr = unsafe { alloc(layout) };
        if ptr.is_null() {
            return None;
        }
        // Populate a translation for every page on this CPU before freeing it.
        for offset in (0..layout.size()).step_by(page_size) {
            unsafe { ptr.add(offset).write_volatile(1) };
        }
        let shootdowns = tlb::shootdown_count();
        unsafe { dealloc(ptr, layout) };
        Some(tlb::shootdown_count() - shootdowns)
    };

    // Warm the heap window before checking the frame count. Its page tables
    // can outlive the allocation that first populates them.
    if exercise(257).is_none() {
        return false;
    }
    let frames_before = mm::frame::stats().free_frames;
    let counts = [exercise(32), exercise(33), exercise(257)];
    let frames_after = mm::frame::stats().free_frames;
    let ok = counts == [Some(1), Some(1), Some(2)] && frames_before == frames_after;
    serial_println!(
        "boot-test: smp page heap shootdowns={:?} frames {}->{}",
        counts,
        frames_before,
        frames_after
    );
    ok
}

fn check_proc_cpuinfo(online: usize) -> bool {
    #[cfg(feature = "procfs")]
    {
        let Ok(bytes) = super::read_file("/proc/cpuinfo") else {
            serial_println!("boot-test: smp failed to read /proc/cpuinfo");
            return false;
        };
        let Ok(text) = core::str::from_utf8(&bytes) else {
            return false;
        };
        let count = text
            .lines()
            .filter(|line| line.starts_with("processor\t:"))
            .count();
        count == online
    }
    #[cfg(not(feature = "procfs"))]
    {
        let _ = online;
        true
    }
}
