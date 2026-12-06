//! Symmetric Multiprocessing (SMP) bring-up and inter-processor helpers.
//!
//! Brings up Application Processors (APs) discovered in the ACPI MADT using
//! the standard Intel `INIT` - `SIPI` - `SIPI` protocol via a relocatable real-
//! mode trampoline copied to a free `< 0xA0000` page.
//!
//! Because UEFI may place the kernel `PML4` above 4 GiB, AP bring-up builds a
//! temporary `< 4 GiB` bootstrap page-table hierarchy (`paging::build_ap_bootstrap_tables`)
//! for the 32-bit -> 64-bit transition. Each AP immediately switches `CR3` to
//! the real 64-bit kernel `PML4` before marking itself online, allowing the BSP
//! to reclaim both the trampoline page and the three temporary table frames
//! once bring-up finishes.

use super::acpi::InterruptTopology;
use super::percpu;
use core::fmt::Write;
use core::sync::atomic::Ordering;

/// Render `/proc/cpuinfo` describing every online logical CPU.
pub fn proc_text() -> alloc::vec::Vec<u8> {
    let mut out = alloc::string::String::new();
    let x2apic = if super::interrupt_controller::x2apic_enabled() {
        "on"
    } else {
        "off"
    };
    let mut first = true;
    for idx in 0..percpu::MAX_CPUS {
        let Some(cpu) = percpu::by_index(idx) else {
            continue;
        };
        if !cpu.online.load(Ordering::Acquire) {
            continue;
        }
        if !first {
            out.push('\n');
        }
        first = false;
        let role = if idx == 0 { "bsp" } else { "ap" };
        let _ = writeln!(out, "processor\t: {}", idx);
        let _ = writeln!(out, "apic_id\t\t: {}", cpu.apic_id());
        let _ = writeln!(out, "role\t\t: {}", role);
        let _ = writeln!(out, "x2apic\t\t: {}", x2apic);
        let _ = writeln!(
            out,
            "timer_ticks\t: {}",
            cpu.timer_ticks.load(Ordering::Relaxed)
        );
    }
    out.into_bytes()
}

/// Boot-time SMP discovery and AP bring-up.
///
/// Must run after [`crate::arch::x86_64::init`], [`crate::time::init`], and
/// (when enabled) [`crate::arch::x86_64::iommu::init`] so APs observe the final
/// x2APIC mode and calibrated LAPIC timer frequency.
///
/// Returns the total number of online CPUs (including the BSP).
#[cfg(feature = "smp")]
pub fn init(topology: Option<&InterruptTopology>) -> usize {
    imp::init(topology)
}

#[cfg(not(feature = "smp"))]
pub fn init(_topology: Option<&InterruptTopology>) -> usize {
    percpu::online_count()
}

/// Release parked APs to start their local timers and enter the scheduler.
#[cfg(feature = "smp")]
pub fn release_aps_to_scheduler() {
    imp::release_aps_to_scheduler();
}

#[cfg(not(feature = "smp"))]
pub fn release_aps_to_scheduler() {}

/// Whether the BSP has released APs into the scheduler.
#[cfg(feature = "smp")]
pub fn is_scheduler_released() -> bool {
    imp::is_scheduler_released()
}

#[cfg(not(feature = "smp"))]
pub fn is_scheduler_released() -> bool {
    false
}

/// Send a reschedule IPI (`IPI_RESCHEDULE`) to a specific logical CPU index.
#[cfg(feature = "smp")]
pub fn send_reschedule_ipi(cpu_index: usize) {
    imp::send_reschedule_ipi(cpu_index);
}

#[cfg(not(feature = "smp"))]
pub fn send_reschedule_ipi(_cpu_index: usize) {}

/// Broadcast a reschedule IPI (`IPI_RESCHEDULE`) to all other online CPUs.
#[cfg(feature = "smp")]
pub fn send_reschedule_ipi_others() {
    imp::send_reschedule_ipi_others();
}

#[cfg(not(feature = "smp"))]
pub fn send_reschedule_ipi_others() {}

#[cfg(feature = "smp")]
mod imp {
    use super::super::acpi::InterruptTopology;
    use super::super::apic::lapic;
    use super::super::cpu;
    use super::super::fpu;
    use super::super::gdt;
    use super::super::idt;
    use super::super::interrupt_controller;
    use super::super::percpu::{self, MAX_CPUS, PerCpu};
    use super::super::syscall;
    use super::super::vectors;
    use crate::cmdline;
    use crate::mm::frame::{self, AllocationConstraints, AllocationOrder, PAGE_SIZE, PhysAddr};
    use crate::mm::kvm::KernelStackAllocation;
    use crate::mm::paging;
    use crate::mm::uaccess;
    use crate::time;
    use alloc::alloc::{Layout, alloc_zeroed};
    use alloc::boxed::Box;
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    /// Flat binary assembled from `ap_trampoline.asm` (`nasm -f bin`).
    const AP_TRAMPOLINE_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ap_trampoline.bin"));

    const MAILBOX_CR3: usize = 0xF00;
    const MAILBOX_STACK: usize = 0xF08;
    const MAILBOX_ENTRY: usize = 0xF10;
    const MAILBOX_PERCPU: usize = 0xF18;

    const _: () = assert!(AP_TRAMPOLINE_BIN.len() <= MAILBOX_CR3);

    /// Per-AP IST stack tops (`[#DF, NMI, #MC]`), written by the BSP before
    /// issuing SIPI and read by the AP inside [`ap_entry_64`].
    static AP_IST_TOPS: [[AtomicU64; 3]; MAX_CPUS] =
        [const { [const { AtomicU64::new(0) }; 3] }; MAX_CPUS];

    /// Flipped to `true` by the BSP right before entering the scheduler.
    static AP_SCHEDULER_READY: AtomicBool = AtomicBool::new(false);

    /// True when the AP brought itself up cleanly and switched off the
    /// bootstrap page tables (before marking itself globally online).
    pub fn is_scheduler_released() -> bool {
        AP_SCHEDULER_READY.load(Ordering::Acquire)
    }

    pub fn release_aps_to_scheduler() {
        AP_SCHEDULER_READY.store(true, Ordering::Release);
        if percpu::online_count() > 1 {
            lapic::send_fixed_ipi_others(vectors::IPI_RESCHEDULE);
        }
    }

    pub fn send_reschedule_ipi(cpu_index: usize) {
        if cpu_index == percpu::cpu_index() {
            return;
        }
        if let Some(target) = percpu::by_index(cpu_index)
            && target.online.load(Ordering::Acquire)
        {
            lapic::send_fixed_ipi(target.apic_id(), vectors::IPI_RESCHEDULE);
        }
    }

    pub fn send_reschedule_ipi_others() {
        if percpu::online_count() > 1 {
            lapic::send_fixed_ipi_others(vectors::IPI_RESCHEDULE);
        }
    }

    pub fn init(topology: Option<&InterruptTopology>) -> usize {
        // Always claim any early-reserved low-memory trampoline frame so it is
        // reclaimed even when SMP is disabled or only 1 CPU is present.
        let reserved_tramp = crate::mm::take_smp_trampoline_frame();

        let params = cmdline::params();
        if let Some(val) = params.get("saeos.smp")
            && matches!(val, "off" | "0" | "false" | "no")
        {
            if let Some(frame) = reserved_tramp {
                frame::free_frame(frame);
            }
            crate::kinfo!("smp: disabled by kernel command line (saeos.smp={})", val);
            return percpu::online_count();
        }

        if !interrupt_controller::is_apic() {
            if let Some(frame) = reserved_tramp {
                frame::free_frame(frame);
            }
            crate::kwarn!("smp: APIC not active; remaining single-CPU");
            return percpu::online_count();
        }

        let Some(topology) = topology else {
            if let Some(frame) = reserved_tramp {
                frame::free_frame(frame);
            }
            return percpu::online_count();
        };

        let bsp_apic_id = lapic::current_apic_id();
        percpu::bsp().set_apic_id(bsp_apic_id);

        let max_cpus = params
            .get("saeos.smp.maxcpus")
            .and_then(|s| s.parse::<usize>().ok())
            .map_or(MAX_CPUS, |n| n.clamp(1, MAX_CPUS));

        if topology.cpu_count <= 1 || max_cpus <= 1 {
            if let Some(frame) = reserved_tramp {
                frame::free_frame(frame);
            }
            return percpu::online_count();
        }

        // Use the early-reserved < 0xA0000 page, or try allocating one now.
        let low_constraints = AllocationConstraints {
            minimum: Some(PhysAddr(0x1000)),
            maximum: Some(PhysAddr(0xA0000)),
        };
        let tramp_frame = match reserved_tramp.or_else(|| {
            frame::alloc_contiguous_in_range(AllocationOrder::ZERO, low_constraints).ok()
        }) {
            Some(frame) => frame,
            None => {
                crate::kwarn!("smp: failed to allocate < 0xA0000 trampoline page");
                return percpu::online_count();
            }
        };
        let sipi_vector = (tramp_frame.0 >> 12) as u8;

        // Allocate temporary `< 4 GiB` bootstrap page tables so UEFI kernels
        // loaded above 4 GiB can still enter 64-bit mode from 32-bit `mov cr3, eax`.
        let Some((boot_pml4, boot_tables)) = paging::build_ap_bootstrap_tables(tramp_frame.0)
        else {
            crate::kwarn!("smp: failed to allocate < 4 GiB bootstrap page tables");
            frame::free_frame(tramp_frame);
            return percpu::online_count();
        };

        let tramp_virt = paging::phys_to_virt(PhysAddr(tramp_frame.0)).0 as *mut u8;
        unsafe {
            core::ptr::write_bytes(tramp_virt, 0, PAGE_SIZE as usize);
            core::ptr::copy_nonoverlapping(
                AP_TRAMPOLINE_BIN.as_ptr(),
                tramp_virt,
                AP_TRAMPOLINE_BIN.len(),
            );
        }

        let mut next_cpu_index: usize = 1;
        let mut failed_aps: usize = 0;

        for cpu_info in &topology.cpus[..topology.cpu_count] {
            if cpu_info.apic_id == bsp_apic_id {
                continue;
            }
            if next_cpu_index >= max_cpus {
                break;
            }

            let Some(ist_tops) = alloc_ap_ist_stacks() else {
                crate::kwarn!("smp: out of memory allocating IST stacks for AP");
                break;
            };
            let Ok(boot_stack) = KernelStackAllocation::new() else {
                crate::kwarn!("smp: out of memory allocating boot stack for AP");
                break;
            };
            let boot_stack_top = boot_stack.bounds().top;
            core::mem::forget(boot_stack);

            for (slot, &top) in AP_IST_TOPS[next_cpu_index].iter().zip(&ist_tops) {
                slot.store(top, Ordering::Release);
            }

            let percpu: &'static PerCpu = Box::leak(Box::new(PerCpu::new(
                next_cpu_index as u32,
                cpu_info.apic_id,
            )));
            percpu::register_ap(percpu);

            // Populate the trampoline mailbox for this AP.
            unsafe {
                let write_u64 = |offset: usize, val: u64| {
                    tramp_virt.add(offset).cast::<u64>().write_volatile(val);
                };
                write_u64(MAILBOX_CR3, boot_pml4.0);
                write_u64(MAILBOX_STACK, boot_stack_top);
                write_u64(MAILBOX_ENTRY, ap_entry_64 as *const () as usize as u64);
                write_u64(MAILBOX_PERCPU, percpu as *const PerCpu as u64);
            }
            core::sync::atomic::fence(Ordering::SeqCst);

            // Intel MP specification INIT - 10 ms - SIPI - 200 us - (optional retry SIPI).
            lapic::send_init_ipi(cpu_info.apic_id);
            delay_us(10_000);
            lapic::send_sipi(cpu_info.apic_id, sipi_vector);

            if !wait_for_online(percpu, 200) {
                lapic::send_sipi(cpu_info.apic_id, sipi_vector);
                let _ = wait_for_online(percpu, 200_000);
            }

            if percpu.online.load(Ordering::Acquire) {
                crate::kdebug!(
                    "smp: CPU {} online (APIC ID {})",
                    next_cpu_index,
                    cpu_info.apic_id
                );
                next_cpu_index += 1;
            } else {
                crate::kwarn!(
                    "smp: AP with APIC ID {} did not respond to INIT-SIPI-SIPI",
                    cpu_info.apic_id
                );
                failed_aps += 1;
            }
        }

        // Every AP that set `online = true` has already switched CR3 to the
        // permanent 64-bit kernel PML4 and left the trampoline page. Reclaim
        // the temporary frames unless an unresponsive AP could still touch them.
        if failed_aps == 0 {
            frame::free_frame(boot_tables[1]);
            frame::free_frame(boot_tables[0]);
            frame::free_frame(boot_pml4);
            frame::free_frame(tramp_frame);
        }

        percpu::online_count()
    }

    fn alloc_ap_ist_stacks() -> Option<[u64; 3]> {
        let size = gdt::IST_STACK_SIZE * 3;
        let layout = Layout::from_size_align(size, 16).ok()?;
        let base = unsafe { alloc_zeroed(layout) } as u64;
        if base == 0 {
            return None;
        }
        let step = gdt::IST_STACK_SIZE as u64;
        Some([base + step, base + step * 2, base + step * 3])
    }

    fn delay_us(micros: u64) {
        let target_ns = micros.saturating_mul(1_000);
        let start = time::now_ns();
        // If TSC is calibrated, `now_ns()` advances even with IF=0.
        // Fall back to a bounded pause loop if `now_ns()` is static (no TSC).
        let mut spins: u64 = 0;
        let max_spins = micros.saturating_mul(500).max(10_000);
        loop {
            let now = time::now_ns();
            if now.saturating_sub(start) >= target_ns {
                break;
            }
            if now == start {
                spins += 1;
                if spins >= max_spins {
                    break;
                }
            }
            core::hint::spin_loop();
        }
    }

    fn wait_for_online(percpu: &PerCpu, timeout_us: u64) -> bool {
        let target_ns = timeout_us.saturating_mul(1_000);
        let start = time::now_ns();
        let mut spins: u64 = 0;
        let max_spins = timeout_us.saturating_mul(500).max(50_000);
        loop {
            if percpu.online.load(Ordering::Acquire) {
                return true;
            }
            let now = time::now_ns();
            if now.saturating_sub(start) >= target_ns {
                return percpu.online.load(Ordering::Acquire);
            }
            if now == start {
                spins += 1;
                if spins >= max_spins {
                    return percpu.online.load(Ordering::Acquire);
                }
            }
            core::hint::spin_loop();
        }
    }

    /// 64-bit higher-half entrypoint jumped to by `ap_trampoline.asm`.
    extern "sysv64" fn ap_entry_64(percpu_ptr: u64) -> ! {
        let percpu = unsafe { &*(percpu_ptr as *const PerCpu) };

        // 1. Load this AP's private GDT, TSS (with IST stacks), IA32_GS_BASE,
        //    and the shared IDT FIRST so `percpu::current()`, `IrqSpinMutex`,
        //    and exception handlers are live for all remaining bring-up.
        //    The temporary bootstrap PML4 already maps the full kernel half.
        let idx = percpu.cpu_index as usize;
        let ist_tops = [
            AP_IST_TOPS[idx][0].load(Ordering::Acquire),
            AP_IST_TOPS[idx][1].load(Ordering::Acquire),
            AP_IST_TOPS[idx][2].load(Ordering::Acquire),
        ];
        unsafe {
            gdt::init_ap(percpu, ist_tops);
        }
        idt::load_on_ap();

        // 2. Program PAT and switch CR3 off the temporary `< 4 GiB` bootstrap
        //    tables onto the permanent 64-bit kernel PML4.
        paging::init_pat_on_ap();
        paging::activate_root(paging::page_table_frame());

        // 3. Enable SSE/x87, SMEP/SMAP protections, and SYSCALL MSRs to match BSP.
        fpu::init();
        uaccess::init_protections();
        syscall::init();

        // 5. Enable this AP's Local APIC (matching BSP's x2APIC mode); its
        //    local timer stays masked until the scheduler releases APs.
        if let Ok(apic_id) = lapic::init_ap(interrupt_controller::x2apic_enabled()) {
            percpu.set_apic_id(apic_id);
        }

        // 6. Announce online status to the BSP. From this point onward the BSP
        //    may reclaim the trampoline and bootstrap page tables, and may send
        //    TLB shootdown / panic-halt IPIs to this CPU.
        percpu::mark_online(percpu);

        // Wait for the BSP to finish early boot and initialize the scheduler.
        // Atomic `sti; hlt` ensures an IPI (including the release broadcast)
        // cannot slip between checking `AP_SCHEDULER_READY` and halting, while
        // letting this AP service TLB shootdowns and panic-halt IPIs immediately.
        loop {
            cpu::cli();
            if AP_SCHEDULER_READY.load(Ordering::Acquire) {
                break;
            }
            unsafe {
                core::arch::asm!("sti", "hlt", options(nomem, nostack, preserves_flags));
            }
        }

        // Start this AP's periodic Local APIC timer and enter the scheduler.
        #[cfg(feature = "apic-timer")]
        crate::time::apic_timer::init_ap();

        crate::scheduler::start_ap()
    }
}
