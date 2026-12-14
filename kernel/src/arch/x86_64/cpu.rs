//! Low-level CPU instruction helpers for x86_64.

#[inline]
pub fn hlt() {
    unsafe {
        core::arch::asm!("hlt", options(nomem, nostack, preserves_flags));
    }
}

#[inline]
pub fn sti() {
    unsafe {
        core::arch::asm!("sti", options(nomem, nostack, preserves_flags));
    }
}

#[inline]
pub fn cli() {
    unsafe {
        core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
    }
}

#[inline]
pub fn interrupts_enabled() -> bool {
    let flags: u64;
    unsafe {
        core::arch::asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags));
    }
    flags & (1 << 9) != 0
}

/// Whether RFLAGS.DF is clear, as the ABI requires at every call: string
/// instructions (`rep movsb` in memcpy) would otherwise run backwards.
#[inline]
pub fn direction_flag_clear() -> bool {
    let flags: u64;
    unsafe {
        core::arch::asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags));
    }
    flags & (1 << 10) == 0
}

#[inline]
pub fn stack_pointer() -> u64 {
    let value: u64;
    unsafe {
        core::arch::asm!("mov {}, rsp", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

#[inline]
pub fn pause() {
    core::hint::spin_loop();
}

/// Reads a byte from the specified I/O port.
///
/// # Safety
/// Reading from arbitrary hardware I/O ports may trigger hardware side effects.
#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    let val: u8;
    unsafe {
        core::arch::asm!("in al, dx", out("al") val, in("dx") port, options(nomem, nostack, preserves_flags));
    }
    val
}

/// Writes a byte to the specified I/O port.
///
/// # Safety
/// Writing to arbitrary hardware I/O ports may trigger hardware side effects.
#[inline]
pub unsafe fn outb(port: u16, val: u8) {
    unsafe {
        core::arch::asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags));
    }
}

/// Reads a 16-bit word from the specified I/O port.
///
/// # Safety
/// Reading from arbitrary hardware I/O ports may trigger hardware side effects.
#[inline]
pub unsafe fn inw(port: u16) -> u16 {
    let val: u16;
    unsafe {
        core::arch::asm!("in ax, dx", out("ax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    }
    val
}

/// Writes a 16-bit word to the specified I/O port.
///
/// # Safety
/// Writing to arbitrary hardware I/O ports may trigger hardware side effects.
#[inline]
pub unsafe fn outw(port: u16, val: u16) {
    unsafe {
        core::arch::asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack, preserves_flags));
    }
}

/// Reads a 32-bit dword from the specified I/O port.
///
/// # Safety
/// Reading from arbitrary hardware I/O ports may trigger hardware side effects.
#[inline]
pub unsafe fn inl(port: u16) -> u32 {
    let val: u32;
    unsafe {
        core::arch::asm!("in eax, dx", out("eax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    }
    val
}

/// Writes a 32-bit dword to the specified I/O port.
///
/// # Safety
/// Writing to arbitrary hardware I/O ports may trigger hardware side effects.
#[inline]
pub unsafe fn outl(port: u16, val: u32) {
    unsafe {
        core::arch::asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack, preserves_flags));
    }
}

/// Pauses momentarily for an I/O operation to complete by writing to port 0x80.
///
/// # Safety
/// Port 0x80 is commonly used as a POST checkpoint scratch port on x86.
#[inline]
pub unsafe fn io_wait() {
    unsafe {
        outb(0x80, 0);
    }
}

/// Reads a 64-bit Model-Specific Register (MSR).
///
/// # Safety
/// Reading unsupported or invalid MSR numbers triggers a General Protection Fault.
#[inline]
pub unsafe fn rdmsr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    unsafe {
        core::arch::asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((high as u64) << 32) | (low as u64)
}

/// Writes to a 64-bit Model-Specific Register (MSR).
///
/// # Safety
/// Writing invalid values or writing to unsupported MSR numbers triggers a General Protection Fault.
#[inline]
pub unsafe fn wrmsr(msr: u32, val: u64) {
    let low = val as u32;
    let high = (val >> 32) as u32;
    unsafe {
        core::arch::asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") low,
            in("edx") high,
            options(nomem, nostack, preserves_flags)
        );
    }
}

#[inline]
pub fn cpuid(eax: u32) -> core::arch::x86_64::CpuidResult {
    core::arch::x86_64::__cpuid(eax)
}

/// Whether CPUID advertises the hardware random-number generator instruction.
#[inline]
pub fn has_rdrand() -> bool {
    cpuid(1).ecx & (1 << 30) != 0
}

/// Request one 64-bit value from the CPU's hardware CSPRNG.
///
/// Returns `None` when the instruction is unavailable or the CPU reports a
/// transient failure. Callers must not substitute timing data for a failure.
#[inline]
pub fn rdrand64() -> Option<u64> {
    if !has_rdrand() {
        return None;
    }
    let value: u64;
    let success: u8;
    unsafe {
        core::arch::asm!(
            "rdrand {value}",
            "setc {success}",
            value = out(reg) value,
            success = out(reg_byte) success,
            options(nomem, nostack)
        );
    }
    (success != 0).then_some(value)
}

/// Enable execution-disable page-table bits when the processor supports them.
/// Firmware commonly leaves this enabled, but the BIOS path must establish it
/// explicitly before the kernel installs mappings containing NX.
pub fn enable_nxe() {
    let extended_max = cpuid(0x8000_0000).eax;
    if extended_max < 0x8000_0001 || cpuid(0x8000_0001).edx & (1 << 20) == 0 {
        return;
    }
    unsafe {
        const EFER: u32 = 0xc000_0080;
        const NXE: u64 = 1 << 11;
        let efer = rdmsr(EFER);
        if efer & NXE == 0 {
            wrmsr(EFER, efer | NXE);
        }
    }
}

/// Reads the current value of the Processor Time Stamp Counter (TSC).
#[inline]
pub fn rdtsc() -> u64 {
    unsafe {
        let (low, high): (u32, u32);
        core::arch::asm!(
            "rdtsc",
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags)
        );
        ((high as u64) << 32) | (low as u64)
    }
}

/// Reads the Time Stamp Counter and Processor ID (RDTSCP).
/// Returns `(tsc, aux)`.
#[inline]
pub fn rdtscp() -> (u64, u32) {
    unsafe {
        let (low, high, aux): (u32, u32, u32);
        core::arch::asm!(
            "rdtscp",
            out("eax") low,
            out("edx") high,
            out("ecx") aux,
            options(nomem, nostack, preserves_flags)
        );
        (((high as u64) << 32) | (low as u64), aux)
    }
}

/// Returns whether the CPU supports the RDTSC instruction.
/// Whether the CPU supports the Page Attribute Table.
pub fn has_pat() -> bool {
    (cpuid(1).edx & (1 << 16)) != 0
}

/// Write back and invalidate all caches.
///
/// # Safety
/// Privileged and slow; only for cache-attribute changes.
pub unsafe fn wbinvd() {
    unsafe { core::arch::asm!("wbinvd", options(nostack, preserves_flags)) };
}

/// Cache line size in bytes for `clflush` (CPUID leaf 1 `EBX[15:8] * 8`).
pub fn clflush_line_size() -> usize {
    let words = ((cpuid(1).ebx >> 8) & 0xff) as usize;
    if words == 0 { 64 } else { words * 8 }
}

/// Flush `[start, start + len)` from the CPU caches to memory so non-coherent
/// hardware page-table walkers (e.g. VT-d with `ECAP.C == 0`) see updates.
///
/// # Safety
/// The range `[start, start + len)` must be mapped and readable.
pub unsafe fn clflush_range(start: usize, len: usize) {
    if len == 0 {
        return;
    }
    let line = clflush_line_size();
    let end = start.saturating_add(len);
    let mut address = start & !(line - 1);
    unsafe {
        core::arch::asm!("mfence", options(nostack, preserves_flags));
        while address < end {
            core::arch::asm!("clflush [{}]", in(reg) address, options(nostack, preserves_flags));
            address = address.saturating_add(line);
        }
        core::arch::asm!("mfence", options(nostack, preserves_flags));
    }
}

pub fn has_rdtsc() -> bool {
    let res = cpuid(1);
    (res.edx & (1 << 4)) != 0
}

/// Returns whether the CPU supports the `RDTSCP` instruction and `IA32_TSC_AUX`.
pub fn has_rdtscp() -> bool {
    let max_ext = cpuid(0x8000_0000).eax;
    if max_ext >= 0x8000_0001 {
        (cpuid(0x8000_0001).edx & (1 << 27)) != 0
    } else {
        false
    }
}

/// Returns whether the CPU supports Invariant TSC (constant rate across ACPI P-, C-, and T-states).
pub fn has_invariant_tsc() -> bool {
    let max_ext = cpuid(0x8000_0000).eax;
    if max_ext >= 0x8000_0007 {
        let res = cpuid(0x8000_0007);
        // Bit 8 of EDX indicates Invariant TSC
        (res.edx & (1 << 8)) != 0
    } else {
        false
    }
}

const IA32_FS_BASE: u32 = 0xc000_0100;
const IA32_GS_BASE: u32 = 0xc000_0101;
const IA32_KERNEL_GS_BASE: u32 = 0xc000_0102;
const IA32_TSC_AUX: u32 = 0xc000_0103;

/// Program `IA32_TSC_AUX` for user-space `RDTSCP` (encodes CPU ID in low 12 bits).
pub fn set_tsc_aux(aux: u32) {
    if has_rdtscp() {
        unsafe { wrmsr(IA32_TSC_AUX, u64::from(aux)) };
    }
}

/// The FS segment base (the user thread pointer). The kernel itself never
/// uses FS, so this is only ever a user value.
pub fn set_fs_base(base: u64) {
    unsafe { wrmsr(IA32_FS_BASE, base) };
}

pub fn fs_base() -> u64 {
    unsafe { rdmsr(IA32_FS_BASE) }
}

/// Active GS segment base (`IA32_GS_BASE`). In Ring 0 this always points to
/// the current CPU's [`super::percpu::PerCpu`] block.
pub fn set_gs_base(base: u64) {
    unsafe { wrmsr(IA32_GS_BASE, base) };
}

pub fn gs_base() -> u64 {
    unsafe { rdmsr(IA32_GS_BASE) }
}

/// Shadow GS segment base swapped with `IA32_GS_BASE` on `swapgs`
/// (`IA32_KERNEL_GS_BASE`). Holds the user GS base while in Ring 0.
pub fn set_kernel_gs_base(base: u64) {
    unsafe { wrmsr(IA32_KERNEL_GS_BASE, base) };
}

pub fn kernel_gs_base() -> u64 {
    unsafe { rdmsr(IA32_KERNEL_GS_BASE) }
}
