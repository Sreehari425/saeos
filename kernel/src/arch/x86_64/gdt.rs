use super::percpu::{self, GDT_ENTRIES, PerCpu};
use core::mem::size_of;
use core::sync::atomic::Ordering;

pub const DOUBLE_FAULT_IST_INDEX: u16 = 0;
pub const NMI_IST_INDEX: u16 = 1;
pub const MACHINE_CHECK_IST_INDEX: u16 = 2;

#[repr(C, packed)]
pub struct TaskStateSegment {
    reserved_1: u32,
    pub privilege_stack_table: [u64; 3],
    reserved_2: u64,
    pub interrupt_stack_table: [u64; 7],
    reserved_3: u64,
    reserved_4: u16,
    pub iomap_base: u16,
}

impl TaskStateSegment {
    pub const fn new() -> Self {
        Self {
            reserved_1: 0,
            privilege_stack_table: [0; 3],
            reserved_2: 0,
            interrupt_stack_table: [0; 7],
            reserved_3: 0,
            reserved_4: 0,
            iomap_base: size_of::<Self>() as u16,
        }
    }
}

impl Default for TaskStateSegment {
    fn default() -> Self {
        Self::new()
    }
}

// 16 KB BSP IST stacks for exceptions that may arrive on an unusable stack.
// Application processors allocate their own IST stacks during SMP bring-up.
pub const IST_STACK_SIZE: usize = 4096 * 4;
#[repr(C, align(16))]
struct IstStack([u8; IST_STACK_SIZE]);
static mut BSP_DOUBLE_FAULT_STACK: IstStack = IstStack([0; IST_STACK_SIZE]);
static mut BSP_NMI_STACK: IstStack = IstStack([0; IST_STACK_SIZE]);
static mut BSP_MACHINE_CHECK_STACK: IstStack = IstStack([0; IST_STACK_SIZE]);

#[repr(C, packed)]
struct GdtDescriptor {
    limit: u16,
    base: u64,
}

/// Segment selectors. The user pair sits directly above the kernel pair in
/// the order `SYSRET` requires: it loads SS from `STAR[63:48] + 8` and CS
/// from `STAR[63:48] + 16`, so `STAR[63:48] = KERNEL_DATA` will select
/// `USER_DATA` and `USER_CODE` (with RPL 3).
pub const KERNEL_CODE: u16 = 0x08;
pub const KERNEL_DATA: u16 = 0x10;
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
pub const TSS_SELECTOR: u16 = 0x28;

/// The descriptors `init` installs, for the boot test to compare against.
pub const KERNEL_CODE_DESCRIPTOR: u64 = 0x0020_9A00_0000_0000;
pub const KERNEL_DATA_DESCRIPTOR: u64 = 0x0000_9200_0000_0000;
/// Present, DPL 3, writable data.
pub const USER_DATA_DESCRIPTOR: u64 = 0x0000_F200_0000_0000;
/// Present, DPL 3, executable, long mode.
pub const USER_CODE_DESCRIPTOR: u64 = 0x0020_FA00_0000_0000;

/// Kernel stack the CPU switches to when an interrupt or exception arrives
/// in user mode. Set on every task switch to the incoming task's stack top.
pub fn set_kernel_stack(top: u64) {
    let cpu = percpu::current();
    unsafe {
        let tss = cpu.tss.get();
        (&raw mut (*tss).privilege_stack_table)
            .cast::<u64>()
            .write_unaligned(top);
    }
    // The syscall entry stub reads it from `gs:[8]`.
    cpu.kernel_stack_top.store(top, Ordering::Relaxed);
}

pub fn kernel_stack() -> u64 {
    let cpu = percpu::current();
    unsafe {
        let tss = cpu.tss.get();
        (&raw const (*tss).privilege_stack_table)
            .cast::<u64>()
            .read_unaligned()
    }
}

/// The live GDT entries and task register, read back from the CPU.
pub fn installed() -> ([u64; GDT_ENTRIES], u16) {
    let mut descriptor = GdtDescriptor { limit: 0, base: 0 };
    let task_register: u16;
    unsafe {
        core::arch::asm!("sgdt [{}]", in(reg) &raw mut descriptor, options(nostack, preserves_flags));
        core::arch::asm!("str {0:x}", out(reg) task_register, options(nomem, nostack, preserves_flags));
    }
    let base = descriptor.base;
    let mut entries = [0u64; GDT_ENTRIES];
    if usize::from(descriptor.limit) + 1 == size_of::<[u64; GDT_ENTRIES]>() {
        for (index, entry) in entries.iter_mut().enumerate() {
            *entry = unsafe { (base as *const u64).add(index).read() };
        }
    }
    (entries, task_register)
}

/// Initialize the Bootstrap Processor's GDT, TSS, IST stacks, and `IA32_GS_BASE`.
pub fn init() {
    let ist_tops = [
        (&raw const BSP_DOUBLE_FAULT_STACK) as u64 + IST_STACK_SIZE as u64,
        (&raw const BSP_NMI_STACK) as u64 + IST_STACK_SIZE as u64,
        (&raw const BSP_MACHINE_CHECK_STACK) as u64 + IST_STACK_SIZE as u64,
    ];
    unsafe {
        load_for_cpu(percpu::bsp(), ist_tops);
    }
    // Loading `gs = 0` inside `load_for_cpu` clears `IA32_GS_BASE`, so install
    // the BSP's per-CPU GS base immediately afterwards.
    percpu::install_bsp_gs();
}

/// Initialize an Application Processor's per-CPU GDT, TSS, IST stacks, and `IA32_GS_BASE`.
///
/// # Safety
/// Must run on the AP that owns `cpu`, with interrupts disabled and valid
/// 16-byte-aligned top addresses in `ist_tops` (`[#DF, NMI, #MC]`).
#[allow(dead_code)]
pub unsafe fn init_ap(cpu: &'static PerCpu, ist_tops: [u64; 3]) {
    unsafe {
        load_for_cpu(cpu, ist_tops);
    }
    percpu::install_ap_gs(cpu);
}

unsafe fn load_for_cpu(cpu: &'static PerCpu, ist_tops: [u64; 3]) {
    unsafe {
        let tss = &mut *cpu.tss.get();
        tss.interrupt_stack_table[DOUBLE_FAULT_IST_INDEX as usize] = ist_tops[0];
        tss.interrupt_stack_table[NMI_IST_INDEX as usize] = ist_tops[1];
        tss.interrupt_stack_table[MACHINE_CHECK_IST_INDEX as usize] = ist_tops[2];

        let gdt = &mut *cpu.gdt.get();
        gdt[0] = 0;
        gdt[1] = KERNEL_CODE_DESCRIPTOR;
        gdt[2] = KERNEL_DATA_DESCRIPTOR;
        gdt[3] = USER_DATA_DESCRIPTOR;
        gdt[4] = USER_CODE_DESCRIPTOR;

        // Entries 5 & 6: 16-byte 64-bit TSS descriptor.
        let tss_ptr = (tss as *const TaskStateSegment) as u64;
        let tss_limit = (size_of::<TaskStateSegment>() - 1) as u64;

        let mut tss_low: u64 = tss_limit & 0xFFFF;
        tss_low |= (tss_ptr & 0x00FF_FFFF) << 16;
        tss_low |= 0x0000_8900_0000_0000;
        tss_low |= ((tss_limit >> 16) & 0x0F) << 48;
        tss_low |= ((tss_ptr >> 24) & 0xFF) << 56;
        gdt[5] = tss_low;
        gdt[6] = tss_ptr >> 32;

        let gdt_descriptor = GdtDescriptor {
            limit: (size_of::<[u64; GDT_ENTRIES]>() - 1) as u16,
            base: gdt.as_ptr() as u64,
        };

        core::arch::asm!(
            "lgdt [{ptr}]",
            ptr = in(reg) &gdt_descriptor,
            options(readonly, nostack, preserves_flags)
        );

        core::arch::asm!(
            "push {code_sel}",
            "lea {tmp}, [2f + rip]",
            "push {tmp}",
            "retfq",
            "2:",
            "mov ss, {data_sel:x}",
            "xor {tmp:e}, {tmp:e}",
            "mov ds, {tmp:x}",
            "mov es, {tmp:x}",
            "mov fs, {tmp:x}",
            "mov gs, {tmp:x}",
            code_sel = in(reg) u64::from(KERNEL_CODE),
            data_sel = in(reg) KERNEL_DATA,
            tmp = out(reg) _,
        );

        core::arch::asm!(
            "ltr {tss_sel:x}",
            tss_sel = in(reg) TSS_SELECTOR,
            options(nomem, nostack, preserves_flags)
        );
    }
}
