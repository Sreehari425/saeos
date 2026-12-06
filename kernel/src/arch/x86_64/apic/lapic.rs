use crate::arch::x86_64::cpu;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const IA32_APIC_BASE_MSR: u32 = 0x1B;
const IA32_APIC_BASE_MSR_X2APIC: u64 = 1 << 10;
const IA32_APIC_BASE_MSR_ENABLE: u64 = 1 << 11;
const IA32_APIC_BASE_MSR_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const X2APIC_MSR_BASE: u32 = 0x800;
const X2APIC_ICR_MSR: u32 = 0x830;

// Register Offsets
const REG_ID: usize = 0x020;
const REG_VERSION: usize = 0x030;
const REG_TPR: usize = 0x080;
const REG_EOI: usize = 0x0B0;
const REG_LDR: usize = 0x0D0;
const REG_DFR: usize = 0x0E0;
const REG_SVR: usize = 0x0F0;
const REG_ESR: usize = 0x280;
const REG_ICR_LOW: usize = 0x300;
const REG_ICR_HIGH: usize = 0x310;
const REG_LVT_TIMER: usize = 0x320;
const REG_LVT_LINT0: usize = 0x350;
const REG_LVT_LINT1: usize = 0x360;
const REG_LVT_ERROR: usize = 0x370;
const REG_TIMER_INIT_COUNT: usize = 0x380;
const REG_TIMER_CURR_COUNT: usize = 0x390;
const REG_TIMER_DIV: usize = 0x3E0;

// ICR flags
const ICR_DELIVERY_STATUS: u32 = 1 << 12;
const ICR_LEVEL_ASSERT: u32 = 1 << 14;
const ICR_DELIVERY_NMI: u32 = 0b100 << 8;
const ICR_DELIVERY_INIT: u32 = 0b101 << 8;
const ICR_DELIVERY_STARTUP: u32 = 0b110 << 8;
const ICR_SHORTHAND_ALL_EXCL_SELF: u32 = 0b11 << 18;

// Global lock-free Local APIC state (same MMIO aperture / x2APIC mode on every CPU).
static LAPIC_MMIO_VIRT: AtomicU64 = AtomicU64::new(0);
static LAPIC_PHYS_BASE: AtomicU64 = AtomicU64::new(0);
static LAPIC_X2APIC: AtomicBool = AtomicBool::new(false);

// SVR Flags
const SVR_APIC_ENABLE: u32 = 1 << 8;
pub const SPURIOUS_INTERRUPT_VECTOR: u8 = 0xFF;

// LVT Flags
const LVT_MASKED: u32 = 1 << 16;
pub const LVT_TIMER_PERIODIC: u32 = 1 << 17;
pub const LVT_TIMER_TSC_DEADLINE: u32 = 2 << 17;

pub struct LocalApic {
    physical_base_addr: u64,
    mapped_base_addr: u64,
    x2apic: bool,
}

impl LocalApic {
    pub const fn new() -> Self {
        Self {
            physical_base_addr: 0,
            mapped_base_addr: 0,
            x2apic: false,
        }
    }

    pub fn is_supported() -> bool {
        let cpuid_res = cpu::cpuid(1);
        (cpuid_res.edx & (1 << 9)) != 0
    }

    /// Whether the CPU advertises x2APIC support (`CPUID.(EAX=1):ECX[21]`).
    pub fn x2apic_supported() -> bool {
        let cpuid_res = cpu::cpuid(1);
        (cpuid_res.ecx & (1 << 21)) != 0
    }

    pub fn is_x2apic(&self) -> bool {
        self.x2apic
    }

    #[inline]
    const fn msr_for(offset: usize) -> u32 {
        X2APIC_MSR_BASE + ((offset as u32) >> 4)
    }

    #[inline]
    unsafe fn read_reg(&self, offset: usize) -> u32 {
        unsafe {
            if self.x2apic {
                cpu::rdmsr(Self::msr_for(offset)) as u32
            } else {
                let ptr = (self.mapped_base_addr + offset as u64) as *const u32;
                read_volatile(ptr)
            }
        }
    }

    #[inline]
    unsafe fn write_reg(&self, offset: usize, value: u32) {
        unsafe {
            if self.x2apic {
                cpu::wrmsr(Self::msr_for(offset), u64::from(value));
            } else {
                let ptr = (self.mapped_base_addr + offset as u64) as *mut u32;
                write_volatile(ptr, value);
            }
        }
    }

    /// Transition an active xAPIC into x2APIC MSR mode (`IA32_APIC_BASE.EXTD = 1`).
    /// Must be called with interrupts disabled and after IOMMU x2APIC Interrupt
    /// Remapping (`EIME=1` / `GAEn=1`) is armed.
    pub fn enable_x2apic(&mut self) -> Result<u32, &'static str> {
        if !Self::x2apic_supported() {
            return Err("CPU does not support x2APIC");
        }
        if self.x2apic {
            return Ok(self.id());
        }
        unsafe {
            let msr = cpu::rdmsr(IA32_APIC_BASE_MSR);
            cpu::wrmsr(
                IA32_APIC_BASE_MSR,
                msr | IA32_APIC_BASE_MSR_ENABLE | IA32_APIC_BASE_MSR_X2APIC,
            );
            self.x2apic = true;
            LAPIC_X2APIC.store(true, Ordering::Release);
            // Clear ESR and ensure SVR remains software-enabled in x2APIC mode.
            self.write_reg(REG_ESR, 0);
            self.write_reg(
                REG_SVR,
                SVR_APIC_ENABLE | (SPURIOUS_INTERRUPT_VECTOR as u32),
            );
            self.eoi();
        }
        Ok(self.id())
    }

    pub fn init(&mut self) -> Result<(), &'static str> {
        if !Self::is_supported() {
            return Err("CPUID reports APIC is not supported");
        }

        unsafe {
            // 1. Read IA32_APIC_BASE MSR and ensure global APIC enable bit is set
            let apic_base_msr = cpu::rdmsr(IA32_APIC_BASE_MSR);
            let msr_base = apic_base_msr & IA32_APIC_BASE_MSR_ADDR_MASK;
            if self.physical_base_addr == 0 {
                return Err("APIC base address was not supplied by ACPI MADT");
            }
            if msr_base != 0 && msr_base != self.physical_base_addr {
                return Err("ACPI LAPIC base disagrees with IA32_APIC_BASE");
            }

            // Ensure APIC global enable bit (bit 11) is set
            if (apic_base_msr & IA32_APIC_BASE_MSR_ENABLE) == 0 {
                cpu::wrmsr(
                    IA32_APIC_BASE_MSR,
                    apic_base_msr | IA32_APIC_BASE_MSR_ENABLE,
                );
            }

            // 2. Set Flat Model in Destination Format Register (DFR)
            self.write_reg(REG_DFR, 0xFFFF_FFFF);

            // 3. Set Logical Destination Register (LDR) to APIC ID 1 in flat mode
            let ldr = (self.read_reg(REG_LDR) & 0x00FF_FFFF) | (1 << 24);
            self.write_reg(REG_LDR, ldr);

            // 4. Set Task Priority Register (TPR) to 0 to accept all interrupt classes
            self.write_reg(REG_TPR, 0);

            // 5. Mask LVT timer, LINT0, LINT1, and Error
            self.write_reg(REG_LVT_TIMER, LVT_MASKED);
            self.write_reg(REG_LVT_LINT0, LVT_MASKED);
            self.write_reg(REG_LVT_LINT1, LVT_MASKED);
            self.write_reg(REG_LVT_ERROR, LVT_MASKED);

            // 6. Clear Error Status Register (ESR)
            self.write_reg(REG_ESR, 0);
            self.write_reg(REG_ESR, 0);

            // 7. Software-Enable Local APIC and set spurious interrupt vector (0xFF)
            self.write_reg(
                REG_SVR,
                SVR_APIC_ENABLE | (SPURIOUS_INTERRUPT_VECTOR as u32),
            );

            // 8. Send initial EOI to clear any pending state
            self.eoi();
        }

        Ok(())
    }

    pub fn set_base_address(&mut self, address: u64) {
        self.physical_base_addr = address;
        self.mapped_base_addr = crate::mm::paging::map_mmio(crate::mm::PhysAddr(address), 0x1000)
            .expect("unable to map interrupt controller registers")
            .0;
        LAPIC_PHYS_BASE.store(address, Ordering::Release);
        LAPIC_MMIO_VIRT.store(self.mapped_base_addr, Ordering::Release);
    }

    pub fn eoi(&self) {
        unsafe {
            self.write_reg(REG_EOI, 0);
        }
    }

    pub fn id(&self) -> u32 {
        unsafe {
            if self.x2apic {
                self.read_reg(REG_ID)
            } else {
                (self.read_reg(REG_ID) >> 24) & 0xFF
            }
        }
    }

    pub fn version(&self) -> u32 {
        unsafe { self.read_reg(REG_VERSION) & 0xFF }
    }

    pub fn base_address(&self) -> u64 {
        self.physical_base_addr
    }

    /// Sets the timer division configuration.
    /// Divider values are encoded as:
    /// 1: 0b1011 (0xB), 2: 0b0000 (0x0), 4: 0b0001 (0x1), 8: 0b0010 (0x2),
    /// 16: 0b0011 (0x3), 32: 0b1000 (0x8), 64: 0b1001 (0x9), 128: 0b1010 (0xA).
    pub fn set_timer_divisor(&self, div_val: u32) {
        unsafe {
            self.write_reg(REG_TIMER_DIV, div_val);
        }
    }

    /// Configures the LVT Timer entry.
    pub fn set_lvt_timer(&self, vector: u8, periodic: bool, masked: bool) {
        let mut flags = vector as u32;
        if periodic {
            flags |= LVT_TIMER_PERIODIC;
        }
        if masked {
            flags |= LVT_MASKED;
        }
        unsafe {
            self.write_reg(REG_LVT_TIMER, flags);
        }
    }

    /// Sets the APIC Timer initial count register.
    pub fn set_timer_initial_count(&self, count: u32) {
        unsafe {
            self.write_reg(REG_TIMER_INIT_COUNT, count);
        }
    }

    /// Reads the APIC Timer current count register.
    pub fn read_timer_current_count(&self) -> u32 {
        unsafe { self.read_reg(REG_TIMER_CURR_COUNT) }
    }

    /// Disables and masks the APIC timer.
    pub fn mask_timer(&self) {
        unsafe {
            let current = self.read_reg(REG_LVT_TIMER);
            self.write_reg(REG_LVT_TIMER, current | LVT_MASKED);
            self.write_reg(REG_TIMER_INIT_COUNT, 0);
        }
    }
}

impl Default for LocalApic {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
unsafe fn read_current_reg(offset: usize) -> u32 {
    unsafe {
        if LAPIC_X2APIC.load(Ordering::Acquire) {
            cpu::rdmsr(LocalApic::msr_for(offset)) as u32
        } else {
            let base = LAPIC_MMIO_VIRT.load(Ordering::Acquire);
            read_volatile((base + offset as u64) as *const u32)
        }
    }
}

#[inline]
unsafe fn write_current_reg(offset: usize, value: u32) {
    unsafe {
        if LAPIC_X2APIC.load(Ordering::Acquire) {
            cpu::wrmsr(LocalApic::msr_for(offset), u64::from(value));
        } else {
            let base = LAPIC_MMIO_VIRT.load(Ordering::Acquire);
            write_volatile((base + offset as u64) as *mut u32, value);
        }
    }
}

/// Lock-free EOI to the running CPU's Local APIC.
#[inline]
pub fn eoi_current() {
    unsafe { write_current_reg(REG_EOI, 0) };
}

/// Lock-free hardware APIC ID of the running CPU.
#[inline]
pub fn current_apic_id() -> u32 {
    unsafe {
        if LAPIC_X2APIC.load(Ordering::Acquire) {
            read_current_reg(REG_ID)
        } else {
            (read_current_reg(REG_ID) >> 24) & 0xFF
        }
    }
}

/// Initialize the Local APIC on an Application Processor, matching the BSP's
/// xAPIC or x2APIC mode. Returns the AP's hardware APIC ID.
pub fn init_ap(enable_x2apic: bool) -> Result<u32, &'static str> {
    if !LocalApic::is_supported() {
        return Err("AP CPUID reports APIC unsupported");
    }
    unsafe {
        let mut msr = cpu::rdmsr(IA32_APIC_BASE_MSR) | IA32_APIC_BASE_MSR_ENABLE;
        if enable_x2apic {
            if !LocalApic::x2apic_supported() {
                return Err("AP does not support x2APIC");
            }
            msr |= IA32_APIC_BASE_MSR_X2APIC;
        }
        cpu::wrmsr(IA32_APIC_BASE_MSR, msr);

        if !enable_x2apic {
            // DFR and LDR are xAPIC-only (writing them in x2APIC mode #GPs).
            write_current_reg(REG_DFR, 0xFFFF_FFFF);
            let ldr = (read_current_reg(REG_LDR) & 0x00FF_FFFF) | (1 << 24);
            write_current_reg(REG_LDR, ldr);
        }
        write_current_reg(REG_TPR, 0);
        write_current_reg(REG_LVT_TIMER, LVT_MASKED);
        write_current_reg(REG_LVT_LINT0, LVT_MASKED);
        write_current_reg(REG_LVT_LINT1, LVT_MASKED);
        write_current_reg(REG_LVT_ERROR, LVT_MASKED);
        write_current_reg(REG_ESR, 0);
        if !enable_x2apic {
            write_current_reg(REG_ESR, 0);
        }
        write_current_reg(
            REG_SVR,
            SVR_APIC_ENABLE | (SPURIOUS_INTERRUPT_VECTOR as u32),
        );
        eoi_current();
    }
    Ok(current_apic_id())
}

/// Start a periodic Local APIC timer on the calling CPU without taking any lock.
pub fn start_periodic_timer_current(vector: u8, divisor: u32, initial_count: u32) {
    unsafe {
        write_current_reg(REG_TIMER_DIV, divisor);
        write_current_reg(REG_LVT_TIMER, u32::from(vector) | LVT_TIMER_PERIODIC);
        write_current_reg(REG_TIMER_INIT_COUNT, initial_count);
    }
}

/// Write an Interrupt Command Register (ICR) entry on the calling CPU,
/// handling both xAPIC MMIO (with delivery-status polling) and x2APIC 64-bit
/// MSR `0x830` (with `mfence` ordering per Intel SDM Vol. 3 §10.12.9).
fn write_icr(dest_apic_id: u32, icr_low: u32) {
    let irq_was_on = cpu::interrupts_enabled();
    cpu::cli();
    unsafe {
        if LAPIC_X2APIC.load(Ordering::Acquire) {
            core::arch::asm!("mfence", options(nostack, preserves_flags));
            let value = (u64::from(dest_apic_id) << 32) | u64::from(icr_low);
            cpu::wrmsr(X2APIC_ICR_MSR, value);
        } else {
            let base = LAPIC_MMIO_VIRT.load(Ordering::Acquire);
            if base == 0 {
                if irq_was_on {
                    cpu::sti();
                }
                return;
            }
            for _ in 0..100_000 {
                if read_volatile((base + REG_ICR_LOW as u64) as *const u32) & ICR_DELIVERY_STATUS
                    == 0
                {
                    break;
                }
                core::hint::spin_loop();
            }
            write_volatile(
                (base + REG_ICR_HIGH as u64) as *mut u32,
                (dest_apic_id & 0xFF) << 24,
            );
            write_volatile((base + REG_ICR_LOW as u64) as *mut u32, icr_low);
            for _ in 0..100_000 {
                if read_volatile((base + REG_ICR_LOW as u64) as *const u32) & ICR_DELIVERY_STATUS
                    == 0
                {
                    break;
                }
                core::hint::spin_loop();
            }
        }
    }
    if irq_was_on {
        cpu::sti();
    }
}

/// Send an INIT IPI (Assert, Edge) to `dest_apic_id` for AP bring-up.
pub fn send_init_ipi(dest_apic_id: u32) {
    write_icr(dest_apic_id, ICR_DELIVERY_INIT | ICR_LEVEL_ASSERT);
}

/// Send a Startup IPI (SIPI) to `dest_apic_id` starting real-mode execution at
/// physical address `(start_page as u64) << 12`.
pub fn send_sipi(dest_apic_id: u32, start_page: u8) {
    write_icr(
        dest_apic_id,
        ICR_DELIVERY_STARTUP | ICR_LEVEL_ASSERT | u32::from(start_page),
    );
}

/// Send a fixed-vector IPI to a single target CPU (`dest_apic_id`).
pub fn send_fixed_ipi(dest_apic_id: u32, vector: u8) {
    write_icr(dest_apic_id, u32::from(vector) | ICR_LEVEL_ASSERT);
}

/// Broadcast a fixed-vector IPI to all CPUs other than the sender.
pub fn send_fixed_ipi_others(vector: u8) {
    write_icr(
        0,
        u32::from(vector) | ICR_LEVEL_ASSERT | ICR_SHORTHAND_ALL_EXCL_SELF,
    );
}

/// Broadcast an NMI to all CPUs other than the sender (used in fatal panic).
#[allow(dead_code)]
pub fn send_nmi_others() {
    write_icr(
        0,
        ICR_DELIVERY_NMI | ICR_LEVEL_ASSERT | ICR_SHORTHAND_ALL_EXCL_SELF,
    );
}
