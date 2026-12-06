//! Dedicated multi-core SMP stress & race-hunting suite (`saeos.test=smp-stress`).
//!
//! Deliberately collides all online cores across:
//! 1. True stale-TLB read verification (warm remote TLBs on `V -> P1`, call
//!    `paging::remap_page(V -> P2)`, verify every remote core immediately reads
//!    `P2` without any local flush or yield).
//! 2. Cross-core allocator hammer across both the small-object (`<= 4 KiB`) and
//!    page-backed (`> 4 KiB`) heaps with deterministic pattern verification and
//!    cross-core alloc -> free handoffs.
//! 3. Hardware collision proof (`AtomicU64::fetch_add` vs safe non-atomic
//!    `load`/`store` RMW) and hot `IrqSpinMutex` contention.
//! 4. Rapid task churn (`spawn` / `yield` / `WaitQueue` / `exit` / `reap`)
//!    hammering `TCB.on_cpu` handoffs and guarded stack shootdowns.
//! 5. Continuous background `edu` PCI MSI interrupt pressure running concurrently
//!    with all four subtests above.

use crate::arch::x86_64::{percpu, tlb};
use crate::drivers::pci::{self, Enable, MappedBar, Msi};
use crate::mm::frame::{self, PhysAddr};
use crate::mm::{self, paging, vmap};
use crate::sync::IrqSpinMutex;
use crate::task::{ExitStatus, WaitQueue};
use crate::{cmdline, scheduler, serial_println, time};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const DEFAULT_ROUNDS: usize = 3;
const DEFAULT_SEED: u64 = 0x5ae0_554d_5000_0001;
const SUBTEST_TIMEOUT_MS: u64 = 30_000;

const CHURN_WAIT_ID: u64 = 9910;
const EDU_IRQ_STATUS: u64 = 0x24;
const EDU_IRQ_RAISE: u64 = 0x60;
const EDU_IRQ_ACK: u64 = 0x64;

/// Fast deterministic PRNG (xorshift64*) for reproducible stress runs.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { DEFAULT_SEED } else { seed })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
}

fn parse_seed(raw: &str) -> Option<u64> {
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        raw.parse::<u64>().ok()
    }
}

// ============================================================================
// Background `edu` MSI interrupt pressure
// ============================================================================

static EDU_BASE: AtomicU64 = AtomicU64::new(0);
static EDU_IRQS: AtomicU64 = AtomicU64::new(0);
static EDU_STOP: AtomicBool = AtomicBool::new(false);
static EDU_KICKER_DONE: AtomicBool = AtomicBool::new(false);

fn edu_msi_handler(_vector: u8) {
    let base = EDU_BASE.load(Ordering::Relaxed);
    if base != 0 {
        let status = unsafe { core::ptr::read_volatile((base + EDU_IRQ_STATUS) as *const u32) };
        unsafe { core::ptr::write_volatile((base + EDU_IRQ_ACK) as *mut u32, status) };
    }
    EDU_IRQS.fetch_add(1, Ordering::Relaxed);
}

fn edu_kicker_task() -> ! {
    let base = EDU_BASE.load(Ordering::Acquire);
    let mut seq: u32 = 1;
    while !EDU_STOP.load(Ordering::Acquire) {
        unsafe {
            core::ptr::write_volatile((base + EDU_IRQ_RAISE) as *mut u32, (seq & 0x7f) | 1);
        }
        seq = seq.wrapping_add(1);
        scheduler::sleep_ms(1);
    }
    EDU_KICKER_DONE.store(true, Ordering::Release);
    scheduler::exit(ExitStatus(0))
}

struct EduIrqStorm {
    msi: Option<Msi>,
    present: bool,
}

impl EduIrqStorm {
    fn start() -> Self {
        let Some(edu) = pci::by_id(0x1234, 0x11e8) else {
            return Self {
                msi: None,
                present: false,
            };
        };
        pci::enable(
            &edu,
            Enable {
                io: false,
                memory: true,
                bus_master: true,
            },
        );
        let Ok(MappedBar::Memory { address, .. }) = pci::map_bar(&edu, 0) else {
            return Self {
                msi: None,
                present: true,
            };
        };
        EDU_BASE.store(address, Ordering::Release);
        EDU_IRQS.store(0, Ordering::Release);
        EDU_STOP.store(false, Ordering::Release);
        EDU_KICKER_DONE.store(false, Ordering::Release);

        let Ok(msi) = pci::enable_msi(&edu, "edu-stress", edu_msi_handler) else {
            return Self {
                msi: None,
                present: true,
            };
        };
        scheduler::spawn_kernel_task(edu_kicker_task, "smp-edu-irq");
        Self {
            msi: Some(msi),
            present: true,
        }
    }

    fn stop(self) -> (bool, u64) {
        if self.msi.is_some() {
            EDU_STOP.store(true, Ordering::Release);
            let deadline = time::ticks().saturating_add(2_000);
            while !EDU_KICKER_DONE.load(Ordering::Acquire) && time::ticks() < deadline {
                scheduler::sleep_ms(2);
            }
        }
        let count = EDU_IRQS.load(Ordering::Acquire);
        drop(self.msi);
        EDU_BASE.store(0, Ordering::Release);
        let ok = !self.present || count > 0;
        (ok, count)
    }
}

// ============================================================================
// Subtest 1: True Stale-TLB Read Verification (remap_page across remote cores)
// ============================================================================

static TLB_VA: AtomicU64 = AtomicU64::new(0);
static TLB_EXPECTED: AtomicU64 = AtomicU64::new(0);
static TLB_EPOCH: AtomicUsize = AtomicUsize::new(0);
static TLB_WARMED: AtomicUsize = AtomicUsize::new(0);
static TLB_CHECKED: AtomicUsize = AtomicUsize::new(0);
static TLB_COORD_CPU: AtomicUsize = AtomicUsize::new(0);
static TLB_REMOTE_CHECKS: AtomicUsize = AtomicUsize::new(0);
static TLB_READERS_SEEN: AtomicU64 = AtomicU64::new(0);
static TLB_WORKERS_DONE: AtomicUsize = AtomicUsize::new(0);
static TLB_STOP: AtomicBool = AtomicBool::new(false);
static TLB_FAILED: AtomicBool = AtomicBool::new(false);
static TLB_FAIL_ITER: AtomicUsize = AtomicUsize::new(0);
static TLB_FAIL_CPU: AtomicUsize = AtomicUsize::new(0);
static TLB_FAIL_EXPECTED: AtomicU64 = AtomicU64::new(0);
static TLB_FAIL_GOT: AtomicU64 = AtomicU64::new(0);

fn tlb_reader_worker() -> ! {
    let va = TLB_VA.load(Ordering::Acquire) as *const u64;
    let mut my_epoch: usize = 1;
    let mut iter: usize = 0;

    loop {
        while TLB_EPOCH.load(Ordering::Acquire) < my_epoch {
            if TLB_STOP.load(Ordering::Acquire) {
                TLB_WORKERS_DONE.fetch_add(1, Ordering::AcqRel);
                scheduler::exit(ExitStatus(0));
            }
            core::hint::spin_loop();
        }
        if TLB_STOP.load(Ordering::Acquire) {
            break;
        }

        // Phase A: Warm this core's hardware TLB by reading the current mapping.
        let warm_expected = TLB_EXPECTED.load(Ordering::Acquire);
        let warm_got = unsafe { core::ptr::read_volatile(va) };
        TLB_READERS_SEEN.fetch_or(1u64 << percpu::cpu_index(), Ordering::AcqRel);
        if warm_got != warm_expected && !TLB_FAILED.swap(true, Ordering::AcqRel) {
            TLB_FAIL_ITER.store(iter, Ordering::Relaxed);
            TLB_FAIL_CPU.store(percpu::cpu_index(), Ordering::Relaxed);
            TLB_FAIL_EXPECTED.store(warm_expected, Ordering::Relaxed);
            TLB_FAIL_GOT.store(warm_got, Ordering::Relaxed);
        }
        TLB_WARMED.fetch_add(1, Ordering::AcqRel);

        // Phase B: Stay hot on this CPU (no yield / no local invlpg) until the
        // coordinator remaps `va` to the alternate physical frame.
        let check_epoch = my_epoch + 1;
        while TLB_EPOCH.load(Ordering::Acquire) < check_epoch {
            if TLB_STOP.load(Ordering::Acquire) {
                TLB_WORKERS_DONE.fetch_add(1, Ordering::AcqRel);
                scheduler::exit(ExitStatus(0));
            }
            core::hint::spin_loop();
        }
        if TLB_STOP.load(Ordering::Acquire) {
            break;
        }

        // Phase C: Immediately read `va`. A broken shootdown reads stale data
        // from the old physical frame here!
        let expected = TLB_EXPECTED.load(Ordering::Acquire);
        let got = unsafe { core::ptr::read_volatile(va) };
        let cpu = percpu::cpu_index();
        TLB_READERS_SEEN.fetch_or(1u64 << cpu, Ordering::AcqRel);
        if cpu != TLB_COORD_CPU.load(Ordering::Acquire) {
            TLB_REMOTE_CHECKS.fetch_add(1, Ordering::AcqRel);
        }
        if got != expected && !TLB_FAILED.swap(true, Ordering::AcqRel) {
            TLB_FAIL_ITER.store(iter, Ordering::Relaxed);
            TLB_FAIL_CPU.store(cpu, Ordering::Relaxed);
            TLB_FAIL_EXPECTED.store(expected, Ordering::Relaxed);
            TLB_FAIL_GOT.store(got, Ordering::Relaxed);
        }
        TLB_CHECKED.fetch_add(1, Ordering::AcqRel);

        my_epoch += 2;
        iter += 1;
    }

    TLB_WORKERS_DONE.fetch_add(1, Ordering::AcqRel);
    scheduler::exit(ExitStatus(0))
}

fn stale_tlb_test(online: usize, rounds: usize, seed: u64) -> (bool, u64) {
    if online < 2 {
        return (true, 0);
    }
    let Some(frame_a) = frame::alloc_frame_zeroed() else {
        serial_println!("smp-stress: stale-tlb failed to allocate frame_a");
        return (false, 0);
    };
    let Some(frame_b) = frame::alloc_frame_zeroed() else {
        frame::free_frame(frame_a);
        serial_println!("smp-stress: stale-tlb failed to allocate frame_b");
        return (false, 0);
    };
    let Ok(va) = vmap::map_frames(&[frame_a]) else {
        frame::free_frame(frame_a);
        frame::free_frame(frame_b);
        serial_println!("smp-stress: stale-tlb failed to vmap test page");
        return (false, 0);
    };

    let mut rng = Rng::new(seed ^ 0x71b0_0001);
    let init_pat = rng.next_u64();
    let ptr_a = paging::phys_to_virt(PhysAddr(frame_a.0)).0 as *mut u64;
    let ptr_b = paging::phys_to_virt(PhysAddr(frame_b.0)).0 as *mut u64;
    unsafe {
        core::ptr::write_volatile(ptr_a, init_pat);
        core::ptr::write_volatile(ptr_b, 0);
    }

    let workers = online - 1;
    let total_iters = rounds * 32;
    TLB_VA.store(va.0, Ordering::Release);
    TLB_EXPECTED.store(init_pat, Ordering::Release);
    TLB_EPOCH.store(0, Ordering::Release);
    TLB_WARMED.store(0, Ordering::Release);
    TLB_CHECKED.store(0, Ordering::Release);
    TLB_COORD_CPU.store(percpu::cpu_index(), Ordering::Release);
    TLB_REMOTE_CHECKS.store(0, Ordering::Release);
    TLB_READERS_SEEN.store(0, Ordering::Release);
    TLB_WORKERS_DONE.store(0, Ordering::Release);
    TLB_STOP.store(false, Ordering::Release);
    TLB_FAILED.store(false, Ordering::Release);

    let shootdowns_before = tlb::shootdown_count();
    for _ in 0..workers {
        scheduler::spawn_kernel_task(tlb_reader_worker, "smp-tlb-reader");
    }

    let mut use_b = true;
    let mut timed_out = false;
    let deadline = time::ticks().saturating_add(SUBTEST_TIMEOUT_MS);

    for iter in 0..total_iters {
        let warm_epoch = iter * 2 + 1;
        TLB_WARMED.store(0, Ordering::Release);
        TLB_EPOCH.store(warm_epoch, Ordering::Release);

        let mut spins = 0u32;
        while TLB_WARMED.load(Ordering::Acquire) < workers {
            if time::ticks() >= deadline {
                timed_out = true;
                break;
            }
            spins = spins.wrapping_add(1);
            if spins.is_multiple_of(10_000) {
                scheduler::yield_now();
            } else {
                core::hint::spin_loop();
            }
        }
        if timed_out || TLB_FAILED.load(Ordering::Acquire) {
            break;
        }

        // Write a fresh pattern into the alternate physical frame and remap `va`.
        let next_pat = rng.next_u64();
        let (alt_frame, alt_ptr) = if use_b {
            (frame_b, ptr_b)
        } else {
            (frame_a, ptr_a)
        };
        unsafe { core::ptr::write_volatile(alt_ptr, next_pat) };

        if let Err(err) = paging::remap_page(va, PhysAddr(alt_frame.0), paging::PageFlags::WRITABLE)
        {
            serial_println!(
                "smp-stress: stale-tlb remap_page failed at iter={} seed={:#x}: {}",
                iter,
                seed,
                err
            );
            TLB_FAILED.store(true, Ordering::Release);
            break;
        }
        use_b = !use_b;

        TLB_COORD_CPU.store(percpu::cpu_index(), Ordering::Release);
        TLB_EXPECTED.store(next_pat, Ordering::Release);
        TLB_CHECKED.store(0, Ordering::Release);
        TLB_EPOCH.store(warm_epoch + 1, Ordering::Release);

        let mut check_spins = 0u32;
        while TLB_CHECKED.load(Ordering::Acquire) < workers {
            if time::ticks() >= deadline {
                timed_out = true;
                break;
            }
            check_spins = check_spins.wrapping_add(1);
            if check_spins.is_multiple_of(10_000) {
                scheduler::yield_now();
            } else {
                core::hint::spin_loop();
            }
        }
        if timed_out || TLB_FAILED.load(Ordering::Acquire) {
            break;
        }
    }

    // Stop all readers before unmapping `va` and freeing frames.
    TLB_STOP.store(true, Ordering::Release);
    TLB_EPOCH.store(usize::MAX, Ordering::Release);
    let stop_deadline = time::ticks().saturating_add(5_000);
    while TLB_WORKERS_DONE.load(Ordering::Acquire) < workers && time::ticks() < stop_deadline {
        scheduler::sleep_ms(2);
    }

    vmap::unmap_frames(va, 1);
    frame::free_frame(frame_a);
    frame::free_frame(frame_b);

    let shootdowns = tlb::shootdown_count().saturating_sub(shootdowns_before);
    let failed = TLB_FAILED.load(Ordering::Acquire);
    let readers_mask = TLB_READERS_SEEN.load(Ordering::Acquire);
    let remote_checks = TLB_REMOTE_CHECKS.load(Ordering::Acquire);
    let workers_done = TLB_WORKERS_DONE.load(Ordering::Acquire);

    if failed {
        serial_println!(
            "smp-stress: stale-tlb FAILED seed={:#x} iter={} cpu={} expected={:#x} got={:#x} shootdowns={}",
            seed,
            TLB_FAIL_ITER.load(Ordering::Relaxed),
            TLB_FAIL_CPU.load(Ordering::Relaxed),
            TLB_FAIL_EXPECTED.load(Ordering::Relaxed),
            TLB_FAIL_GOT.load(Ordering::Relaxed),
            shootdowns
        );
    } else if timed_out {
        serial_println!(
            "smp-stress: stale-tlb TIMEOUT seed={:#x} readers_mask={:#x} remote_checks={} shootdowns={}",
            seed,
            readers_mask,
            remote_checks,
            shootdowns
        );
    }

    let ok = !failed
        && !timed_out
        && workers_done == workers
        && remote_checks > 0
        && shootdowns >= total_iters as u64;
    if !ok && !failed && !timed_out {
        serial_println!(
            "smp-stress: stale-tlb INVARIANT FAILED seed={:#x} workers_done={}/{} remote_checks={} readers_mask={:#x} shootdowns={}/{}",
            seed,
            workers_done,
            workers,
            remote_checks,
            readers_mask,
            shootdowns,
            total_iters
        );
    }
    (ok, shootdowns)
}

// ============================================================================
// Subtest 2: Cross-Core Allocator Hammer (small-object + page-backed heap)
// ============================================================================

struct TaggedBuf {
    data: Vec<u8>,
    worker_id: usize,
    iter: usize,
    alloc_cpu: usize,
}

static ALLOC_HANDOFF: IrqSpinMutex<Vec<TaggedBuf>> = IrqSpinMutex::new(Vec::new());
static ALLOC_NEXT_ID: AtomicUsize = AtomicUsize::new(0);
static ALLOC_DONE: AtomicUsize = AtomicUsize::new(0);
static ALLOC_ITERS: AtomicUsize = AtomicUsize::new(0);
static ALLOC_SEED: AtomicU64 = AtomicU64::new(0);
static ALLOC_CROSS_FREES: AtomicU64 = AtomicU64::new(0);
static ALLOC_FAILED: AtomicBool = AtomicBool::new(false);

const ALLOC_SIZES: [usize; 12] = [
    16, 32, 64, 128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768,
];

#[inline]
fn pattern_byte(seed: u64, worker_id: usize, iter: usize, offset: usize) -> u8 {
    let mix = seed ^ ((worker_id as u64) << 40) ^ ((iter as u64) << 20) ^ (offset as u64);
    (mix.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as u8
}

fn fill_and_tag(seed: u64, worker_id: usize, iter: usize, size: usize) -> TaggedBuf {
    let mut data = alloc::vec![0u8; size];
    let stride = if size > 4096 { 64 } else { 1 };
    let mut i = 0;
    while i < size {
        data[i] = pattern_byte(seed, worker_id, iter, i);
        i += stride;
    }
    data[size - 1] = pattern_byte(seed, worker_id, iter, size - 1);
    TaggedBuf {
        data,
        worker_id,
        iter,
        alloc_cpu: percpu::cpu_index(),
    }
}

fn verify_tagged(seed: u64, buf: &TaggedBuf) -> bool {
    let size = buf.data.len();
    let stride = if size > 4096 { 64 } else { 1 };
    let mut i = 0;
    while i < size {
        let want = pattern_byte(seed, buf.worker_id, buf.iter, i);
        if buf.data[i] != want {
            serial_println!(
                "smp-stress: alloc corruption seed={:#x} worker={} iter={} size={} off={} want={:#x} got={:#x}",
                seed,
                buf.worker_id,
                buf.iter,
                size,
                i,
                want,
                buf.data[i]
            );
            return false;
        }
        i += stride;
    }
    let want_last = pattern_byte(seed, buf.worker_id, buf.iter, size - 1);
    if buf.data[size - 1] != want_last {
        serial_println!(
            "smp-stress: alloc tail corruption seed={:#x} worker={} iter={} size={}",
            seed,
            buf.worker_id,
            buf.iter,
            size
        );
        return false;
    }
    true
}

fn alloc_hammer_worker() -> ! {
    let worker_id = ALLOC_NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let iters = ALLOC_ITERS.load(Ordering::Acquire);
    let seed = ALLOC_SEED.load(Ordering::Acquire);
    let mut rng = Rng::new(seed ^ ((worker_id as u64 + 1).wrapping_mul(0xa5a5_5a5a_1234_5678)));

    for iter in 0..iters {
        if ALLOC_FAILED.load(Ordering::Acquire) {
            break;
        }
        let size = ALLOC_SIZES[(rng.next_u64() as usize) % ALLOC_SIZES.len()];
        let buf = fill_and_tag(seed, worker_id, iter, size);
        let my_cpu = percpu::cpu_index();

        if iter & 1 == 0 {
            if !verify_tagged(seed, &buf) {
                ALLOC_FAILED.store(true, Ordering::Release);
                break;
            }
            drop(buf);
        } else {
            let popped = {
                let mut q = ALLOC_HANDOFF.lock();
                if q.len() < 64 {
                    q.push(buf);
                } else {
                    drop(q);
                    if !verify_tagged(seed, &buf) {
                        ALLOC_FAILED.store(true, Ordering::Release);
                        break;
                    }
                    drop(buf);
                    continue;
                }
                // Prefer popping a buffer allocated on a DIFFERENT CPU.
                if let Some(pos) = q.iter().position(|b| b.alloc_cpu != my_cpu) {
                    Some(q.swap_remove(pos))
                } else if q.len() > 8 {
                    Some(q.swap_remove(0))
                } else {
                    None
                }
            };
            if let Some(other) = popped {
                if other.alloc_cpu != my_cpu {
                    ALLOC_CROSS_FREES.fetch_add(1, Ordering::Relaxed);
                }
                if !verify_tagged(seed, &other) {
                    ALLOC_FAILED.store(true, Ordering::Release);
                    break;
                }
                drop(other);
            }
        }
    }

    ALLOC_DONE.fetch_add(1, Ordering::AcqRel);
    scheduler::exit(ExitStatus(0))
}

fn allocator_hammer_test(
    online: usize,
    rounds: usize,
    seed: u64,
    check_page_heap: bool,
) -> (bool, u64) {
    let iters = rounds * 64;
    let page_heap_before = mm::heap::stats().page_heap_pages;
    ALLOC_NEXT_ID.store(0, Ordering::Release);
    ALLOC_DONE.store(0, Ordering::Release);
    ALLOC_ITERS.store(iters, Ordering::Release);
    ALLOC_SEED.store(seed, Ordering::Release);
    ALLOC_CROSS_FREES.store(0, Ordering::Release);
    ALLOC_FAILED.store(false, Ordering::Release);
    ALLOC_HANDOFF.lock().clear();

    for _ in 0..online {
        scheduler::spawn_kernel_task(alloc_hammer_worker, "smp-alloc");
    }

    let deadline = time::ticks().saturating_add(SUBTEST_TIMEOUT_MS);
    while ALLOC_DONE.load(Ordering::Acquire) < online && time::ticks() < deadline {
        scheduler::sleep_ms(5);
    }

    // Drain and verify any remaining handoff buffers.
    let mut drain_ok = true;
    loop {
        let item = ALLOC_HANDOFF.lock().pop();
        let Some(buf) = item else { break };
        if !verify_tagged(seed, &buf) {
            drain_ok = false;
        }
    }
    ALLOC_HANDOFF.lock().shrink_to_fit();

    let heap_ok = mm::heap::validate();
    let page_heap_after = mm::heap::stats().page_heap_pages;
    let page_heap_ok = !check_page_heap || page_heap_before == page_heap_after;
    let cross_frees = ALLOC_CROSS_FREES.load(Ordering::Acquire);
    let ok = ALLOC_DONE.load(Ordering::Acquire) == online
        && !ALLOC_FAILED.load(Ordering::Acquire)
        && drain_ok
        && heap_ok
        && page_heap_ok;
    if !ok {
        serial_println!(
            "smp-stress: alloc FAILED seed={:#x} done={}/{} failed={} drain_ok={} heap_ok={} page_heap={}->{}",
            seed,
            ALLOC_DONE.load(Ordering::Acquire),
            online,
            ALLOC_FAILED.load(Ordering::Acquire),
            drain_ok,
            heap_ok,
            page_heap_before,
            page_heap_after
        );
    }
    (ok, cross_frees)
}

// ============================================================================
// Subtest 3: Collision Proof (Atomic vs Racy RMW) & Hot Spinlock Exactness
// ============================================================================

static COLLIDE_TARGET: AtomicUsize = AtomicUsize::new(0);
static COLLIDE_READY: AtomicUsize = AtomicUsize::new(0);
static COLLIDE_DONE: AtomicUsize = AtomicUsize::new(0);
static COLLIDE_COUNTER_ITERS: AtomicU64 = AtomicU64::new(0);
static COLLIDE_LOCK_ITERS: AtomicU64 = AtomicU64::new(0);
static COLLIDE_ATOMIC: AtomicU64 = AtomicU64::new(0);
static COLLIDE_RACY: AtomicU64 = AtomicU64::new(0);
static COLLIDE_HOT_LOCK: IrqSpinMutex<u64> = IrqSpinMutex::new(0);

fn collide_worker() -> ! {
    let target = COLLIDE_TARGET.load(Ordering::Acquire);
    let counter_iters = COLLIDE_COUNTER_ITERS.load(Ordering::Acquire);
    let lock_iters = COLLIDE_LOCK_ITERS.load(Ordering::Acquire);

    COLLIDE_READY.fetch_add(1, Ordering::AcqRel);
    let barrier_deadline = time::ticks().saturating_add(5_000);
    while COLLIDE_READY.load(Ordering::Acquire) < target && time::ticks() < barrier_deadline {
        core::hint::spin_loop();
    }

    for _ in 0..counter_iters {
        COLLIDE_ATOMIC.fetch_add(1, Ordering::Relaxed);
        // Legal, UB-free non-atomic read-modify-write baseline: reliably loses
        // increments when multiple cores run concurrently in hardware.
        let v = COLLIDE_RACY.load(Ordering::Relaxed);
        COLLIDE_RACY.store(v.wrapping_add(1), Ordering::Relaxed);
    }

    for _ in 0..lock_iters {
        let mut guard = COLLIDE_HOT_LOCK.lock();
        *guard = guard.wrapping_add(1);
    }

    COLLIDE_DONE.fetch_add(1, Ordering::AcqRel);
    scheduler::exit(ExitStatus(0))
}

fn counter_and_lock_test(online: usize, rounds: usize, seed: u64) -> (bool, u64) {
    let counter_iters: u64 = 50_000 * (rounds as u64);
    let lock_iters: u64 = 10_000 * (rounds as u64);

    COLLIDE_TARGET.store(online, Ordering::Release);
    COLLIDE_READY.store(0, Ordering::Release);
    COLLIDE_DONE.store(0, Ordering::Release);
    COLLIDE_COUNTER_ITERS.store(counter_iters, Ordering::Release);
    COLLIDE_LOCK_ITERS.store(lock_iters, Ordering::Release);
    COLLIDE_ATOMIC.store(0, Ordering::Release);
    COLLIDE_RACY.store(0, Ordering::Release);
    *COLLIDE_HOT_LOCK.lock() = 0;

    for _ in 0..online {
        scheduler::spawn_kernel_task(collide_worker, "smp-collide");
    }

    let deadline = time::ticks().saturating_add(SUBTEST_TIMEOUT_MS);
    while COLLIDE_DONE.load(Ordering::Acquire) < online && time::ticks() < deadline {
        scheduler::sleep_ms(5);
    }

    let expected_atomic = (online as u64) * counter_iters;
    let got_atomic = COLLIDE_ATOMIC.load(Ordering::Acquire);
    let got_racy = COLLIDE_RACY.load(Ordering::Acquire);
    let racy_lost = expected_atomic.saturating_sub(got_racy);

    let expected_lock = (online as u64) * lock_iters;
    let got_lock = *COLLIDE_HOT_LOCK.lock();

    let ok = COLLIDE_DONE.load(Ordering::Acquire) == online
        && got_atomic == expected_atomic
        && got_lock == expected_lock;
    if !ok {
        serial_println!(
            "smp-stress: collide/lock FAILED seed={:#x} done={}/{} atomic={}/{} lock={}/{}",
            seed,
            COLLIDE_DONE.load(Ordering::Acquire),
            online,
            got_atomic,
            expected_atomic,
            got_lock,
            expected_lock
        );
    }
    (ok, racy_lost)
}

// ============================================================================
// Subtest 4: Rapid Task Churn Storm (spawn / yield / WaitQueue / exit / reap)
// ============================================================================

static CHURN_WAIT: IrqSpinMutex<WaitQueue> = IrqSpinMutex::new(WaitQueue::new(CHURN_WAIT_ID));
static CHURN_SPAWNERS_DONE: AtomicUsize = AtomicUsize::new(0);
static CHURN_LEAVES_DONE: AtomicUsize = AtomicUsize::new(0);
static CHURN_WAVES: AtomicUsize = AtomicUsize::new(0);
static CHURN_CPUS: AtomicU64 = AtomicU64::new(0);

const CHURN_WAVE_SIZE: usize = 4;

fn churn_leaf_task() -> ! {
    let mut scratch = alloc::vec![0x5au8; 256];
    scratch[0] ^= percpu::cpu_index() as u8;
    core::hint::black_box(&scratch);
    CHURN_CPUS.fetch_or(1u64 << percpu::cpu_index(), Ordering::AcqRel);
    scheduler::yield_now();
    CHURN_LEAVES_DONE.fetch_add(1, Ordering::AcqRel);
    scheduler::wake_all(&CHURN_WAIT);
    scheduler::exit(ExitStatus(0))
}

fn churn_spawner_task() -> ! {
    CHURN_CPUS.fetch_or(1u64 << percpu::cpu_index(), Ordering::AcqRel);
    let waves = CHURN_WAVES.load(Ordering::Acquire);
    for _ in 0..waves {
        let base = CHURN_LEAVES_DONE.load(Ordering::Acquire);
        for _ in 0..CHURN_WAVE_SIZE {
            scheduler::spawn_kernel_task(churn_leaf_task, "smp-churn");
        }
        // Wait until at least one wave's worth of leaves finishes so concurrent
        // stack usage stays bounded even at 16 CPUs.
        let target = base + CHURN_WAVE_SIZE;
        scheduler::wait_event(&CHURN_WAIT, || {
            CHURN_LEAVES_DONE.load(Ordering::Acquire) >= target
        });
    }
    CHURN_SPAWNERS_DONE.fetch_add(1, Ordering::AcqRel);
    scheduler::exit(ExitStatus(0))
}

fn task_churn_test(online: usize, rounds: usize, seed: u64) -> (bool, usize, u64) {
    let waves = rounds * 3;
    let expected_leaves = online * waves * CHURN_WAVE_SIZE;
    CHURN_SPAWNERS_DONE.store(0, Ordering::Release);
    CHURN_LEAVES_DONE.store(0, Ordering::Release);
    CHURN_WAVES.store(waves, Ordering::Release);
    CHURN_CPUS.store(0, Ordering::Release);

    for _ in 0..online {
        scheduler::spawn_kernel_task(churn_spawner_task, "smp-spawner");
    }

    let deadline = time::ticks().saturating_add(SUBTEST_TIMEOUT_MS);
    while (CHURN_SPAWNERS_DONE.load(Ordering::Acquire) < online
        || CHURN_LEAVES_DONE.load(Ordering::Acquire) < expected_leaves)
        && time::ticks() < deadline
    {
        scheduler::sleep_ms(5);
    }

    let completed = CHURN_LEAVES_DONE.load(Ordering::Acquire);
    let cpus = CHURN_CPUS.load(Ordering::Acquire);
    let ok = CHURN_SPAWNERS_DONE.load(Ordering::Acquire) == online && completed == expected_leaves;
    if !ok {
        serial_println!(
            "smp-stress: churn FAILED seed={:#x} spawners={}/{} leaves={}/{} cpus={:#x}",
            seed,
            CHURN_SPAWNERS_DONE.load(Ordering::Acquire),
            online,
            completed,
            expected_leaves,
            cpus
        );
    }
    (ok, completed, cpus)
}

// ============================================================================
// Suite Entrypoint (`saeos.test=smp-stress`)
// ============================================================================

pub fn run() -> bool {
    let params = cmdline::params();
    let online = percpu::online_count();
    let expected_cpus = params
        .get("saeos.test.smp")
        .and_then(|s| s.parse::<usize>().ok());
    let rounds = params
        .get("saeos.test.smp.rounds")
        .and_then(|s| s.parse::<usize>().ok())
        .map_or(DEFAULT_ROUNDS, |r| r.max(1));
    let seed = params
        .get("saeos.test.smp.seed")
        .and_then(parse_seed)
        .unwrap_or(DEFAULT_SEED);

    serial_println!(
        "smp-stress: starting cpus={} expected={:?} rounds={} seed={:#x}",
        online,
        expected_cpus,
        rounds,
        seed
    );

    if let Some(want) = expected_cpus
        && online != want
    {
        serial_println!(
            "smp-stress: CPU count mismatch: want={} got={}",
            want,
            online
        );
        return false;
    }

    // Start background `edu` MSI storm across all rounds. Because `smp-edu-irq`
    // stays alive for the whole loop, comparing `settled_free_frames()` after
    // round 0 against the final round checks exact frame reclamation without
    // false positives from one-time kernel page-table allocations in round 0.
    let edu_storm = EduIrqStorm::start();

    let mut tlb_ok = true;
    let mut alloc_ok = true;
    let mut collide_ok = true;
    let mut churn_ok = true;
    let mut total_shootdowns: u64 = 0;
    let mut total_cross_frees: u64 = 0;
    let mut total_racy_lost: u64 = 0;
    let mut total_churn_leaves: usize = 0;
    let mut all_churn_cpus: u64 = 0;

    let mut frames_ok = true;
    let mut frames_before_last_churn: u64 = 0;
    let mut frames_after_last_churn: u64 = 0;

    for round in 0..rounds {
        let round_seed = seed.wrapping_add((round as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));

        let tlb_frames_before = super::user::settled_free_frames();
        let (ok, shootdowns) = stale_tlb_test(online, 1, round_seed);
        tlb_ok &= ok;
        total_shootdowns += shootdowns;
        let tlb_frames_after = super::user::settled_free_frames();
        if round > 0 && tlb_frames_before != tlb_frames_after {
            serial_println!(
                "smp-stress: stale-tlb frame leak round={} {}->{}",
                round,
                tlb_frames_before,
                tlb_frames_after
            );
            frames_ok = false;
        }

        let (ok, cross_frees) = allocator_hammer_test(online, 1, round_seed, round > 0);
        alloc_ok &= ok;
        total_cross_frees += cross_frees;

        let (ok, racy_lost) = counter_and_lock_test(online, 1, round_seed);
        collide_ok &= ok;
        total_racy_lost += racy_lost;

        let churn_frames_before = super::user::settled_free_frames();
        let stacks_before = mm::kvm::stacks_in_use();
        let (ok, leaves, cpus) = task_churn_test(online, 1, round_seed);
        churn_ok &= ok;
        total_churn_leaves += leaves;
        all_churn_cpus |= cpus;
        let churn_frames_after = super::user::settled_free_frames();
        let stacks_after = mm::kvm::stacks_in_use();
        frames_before_last_churn = churn_frames_before;
        frames_after_last_churn = churn_frames_after;
        if stacks_before != stacks_after {
            serial_println!(
                "smp-stress: churn stack leak round={} stacks {}->{}",
                round,
                stacks_before,
                stacks_after
            );
            frames_ok = false;
        }
        // Each kernel stack is 16 frames (64 KiB). After round 0, peak
        // concurrency on high core counts (e.g. 16 CPUs) can still nudge past
        // a 2 MiB PT boundary in STACK_ARENA (1 permanent PT frame per 16
        // slots), so bound any frame delta well below 1 stack (< 16 frames)
        // while `stacks_before == stacks_after` proves 0 stacks leaked.
        if round > 0 && churn_frames_before.saturating_sub(churn_frames_after) > 4 {
            serial_println!(
                "smp-stress: churn frame leak round={} {}->{}",
                round,
                churn_frames_before,
                churn_frames_after
            );
            frames_ok = false;
        }

        if !(tlb_ok && alloc_ok && collide_ok && churn_ok && frames_ok) {
            serial_println!(
                "smp-stress: aborting early at round={} seed={:#x}",
                round,
                round_seed
            );
            break;
        }
    }

    let (irq_ok, msi_irqs) = edu_storm.stop();
    let churn_ok = churn_ok && (online == 1 || all_churn_cpus.count_ones() >= 2);

    let passed = tlb_ok && alloc_ok && collide_ok && churn_ok && irq_ok && frames_ok;
    serial_println!(
        "smp-stress: cpus={} rounds={} seed={:#x} stale-tlb={} (shootdowns={}) alloc={} (cross_frees={}) collide-lock={} (racy_lost={}) churn={} (leaves={}, cpus={:#x}) irq={} (msis={}) frames={} ({}->{}) -> {}",
        online,
        rounds,
        seed,
        verdict(tlb_ok),
        total_shootdowns,
        verdict(alloc_ok),
        total_cross_frees,
        verdict(collide_ok),
        total_racy_lost,
        verdict(churn_ok),
        total_churn_leaves,
        all_churn_cpus,
        verdict(irq_ok),
        msi_irqs,
        verdict(frames_ok),
        frames_before_last_churn,
        frames_after_last_churn,
        verdict(passed)
    );
    passed
}

fn verdict(ok: bool) -> &'static str {
    if ok { "pass" } else { "FAIL" }
}
