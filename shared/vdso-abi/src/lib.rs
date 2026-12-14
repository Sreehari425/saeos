//! Shared ABI between the SaeOS kernel and the kernel-injected ELF64 vDSO.
//!
//! Both the kernel (`kernel/src/time` and `kernel/src/vdso.rs`) and the
//! standalone vDSO (`kernel/vdso/vdso.rs`) use this exact `VvarData` layout
//! and fixed-point TSC conversion math so alternating syscall and vDSO reads
//! are strictly monotonic with respect to one another.

#![no_std]

use core::sync::atomic::{AtomicU32, AtomicU64};

/// Current `VvarData::version` value.
pub const VVAR_VERSION: u32 = 1;

/// `VvarData::clock_mode`: userspace must fall back to the kernel syscall.
pub const CLOCK_MODE_SYSCALL: u32 = 0;
/// `VvarData::clock_mode`: userspace reads TSC and converts via `tsc_mult`/`tsc_shift`.
pub const CLOCK_MODE_TSC: u32 = 1;
/// `VvarData::clock_mode`: userspace reads `ticks_ns` (1 ms tick resolution).
pub const CLOCK_MODE_TICKS: u32 = 2;

/// `VvarData::flags`: CPU supports `RDTSCP` and kernel programmed `IA32_TSC_AUX`.
pub const VVAR_FLAG_RDTSCP: u32 = 1 << 0;
/// `VvarData::flags`: `boot_epoch_ns` is valid and `CLOCK_REALTIME` is available.
pub const VVAR_FLAG_REALTIME: u32 = 1 << 1;

/// Fixed-point shift used for TSC-to-nanosecond conversion.
pub const TSC_SHIFT: u32 = 32;

/// Nanoseconds per second.
pub const NANOS_PER_SECOND: u64 = 1_000_000_000;

/// Linux-compatible POSIX clock identifiers.
pub const CLOCK_REALTIME: i32 = 0;
pub const CLOCK_MONOTONIC: i32 = 1;
pub const CLOCK_PROCESS_CPUTIME_ID: i32 = 2;
pub const CLOCK_REALTIME_COARSE: i32 = 5;
pub const CLOCK_MONOTONIC_COARSE: i32 = 6;
pub const CLOCK_BOOTTIME: i32 = 7;

/// Kernel-maintained read-only data page mapped at `[vvar]` immediately below `[vdso]`.
///
/// Readers follow a standard seqlock protocol on `seq`:
/// 1. Load `seq` (`Acquire`); retry if odd (writer active).
/// 2. Read the fields (and `rdtsc`/`rdtscp` for TSC mode).
/// 3. Issue a read barrier and reload `seq`; retry if it changed.
#[repr(C, align(64))]
pub struct VvarData {
    /// Seqlock counter: odd while the kernel is updating fields, even when consistent.
    pub seq: AtomicU32,
    /// ABI version (`VVAR_VERSION`).
    pub version: u32,
    /// Active monotonic clock source (`CLOCK_MODE_*`).
    pub clock_mode: u32,
    /// Feature flags (`VVAR_FLAG_*`).
    pub flags: u32,
    /// Raw TSC cycle count recorded at time initialization.
    pub tsc_base: u64,
    /// Precomputed multiplier: `((1_000_000_000u128 << tsc_shift) / tsc_hz)`.
    pub tsc_mult: u64,
    /// Fixed-point right shift (`TSC_SHIFT`).
    pub tsc_shift: u32,
    /// Reserved padding for explicit 8-byte alignment.
    pub _pad0: u32,
    /// Unix epoch nanoseconds corresponding to `tsc_base` (0 if RTC unavailable).
    pub boot_epoch_ns: u64,
    /// Monotonic nanoseconds updated on each timer tick (for coarse clocks & tick fallback).
    pub ticks_ns: AtomicU64,
}

const _: () = {
    assert!(core::mem::size_of::<VvarData>() <= 4096);
    assert!(core::mem::align_of::<VvarData>() == 64);
};

/// Compute `(mult, shift)` for converting TSC cycle deltas to nanoseconds via
/// [`cycles_to_nanos`].
///
/// With `shift = 32`, `mult` fits in `u64` for every `hz >= 1 Hz`, has < 0.5 ppb
/// quantization error for typical GHz CPUs, and `cycles * mult` does not overflow
/// 128 bits until ~584 years of continuous uptime.
#[inline]
pub const fn compute_tsc_mult(hz: u64) -> (u64, u32) {
    if hz == 0 {
        return (0, TSC_SHIFT);
    }
    let mult = ((NANOS_PER_SECOND as u128) << TSC_SHIFT) / (hz as u128);
    (mult as u64, TSC_SHIFT)
}

/// Convert a TSC cycle delta to nanoseconds using precomputed `(mult, shift)`.
///
/// On `x86_64`, this compiles to a single `mul` + `shrd` with no calls into
/// `compiler_builtins`.
#[inline]
pub const fn cycles_to_nanos(cycles: u64, mult: u64, shift: u32) -> u64 {
    (((cycles as u128).wrapping_mul(mult as u128)) >> shift) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tsc_mult_accuracy_across_frequencies() {
        for hz in [
            10_000_000u64,    // 10 MHz
            100_000_000,      // 100 MHz
            1_000_000_000,    // 1 GHz
            2_000_000_000,    // 2 GHz
            2_496_123_456,    // non-round 2.496 GHz
            3_600_000_000,    // 3.6 GHz
            5_000_000_000,    // 5 GHz
        ] {
            let (mult, shift) = compute_tsc_mult(hz);
            assert!(mult > 0);
            assert_eq!(shift, TSC_SHIFT);

            // 1 second of cycles should convert to within 1 ns of 1e9.
            let one_sec = cycles_to_nanos(hz, mult, shift);
            assert!(
                one_sec.abs_diff(NANOS_PER_SECOND) <= 1,
                "hz={hz}: got {one_sec} ns"
            );

            // 1000 seconds of cycles should match exact u128 division within 1 us.
            let cycles = hz.saturating_mul(1000);
            let exact = ((cycles as u128 * NANOS_PER_SECOND as u128) / hz as u128) as u64;
            let fast = cycles_to_nanos(cycles, mult, shift);
            assert!(
                fast.abs_diff(exact) <= 1000,
                "hz={hz}: fast={fast} exact={exact}"
            );
        }
    }

    #[test]
    fn tsc_mult_zero_hz_is_safe() {
        let (mult, shift) = compute_tsc_mult(0);
        assert_eq!(mult, 0);
        assert_eq!(cycles_to_nanos(123_456, mult, shift), 0);
    }

    #[test]
    fn multi_year_uptime_no_overflow() {
        let hz = 4_000_000_000u64; // 4 GHz
        let (mult, shift) = compute_tsc_mult(hz);
        // 10 years of seconds at 4 GHz.
        let ten_years_sec = 10u64 * 365 * 86_400;
        let cycles = hz * ten_years_sec;
        let nanos = cycles_to_nanos(cycles, mult, shift);
        assert_eq!(nanos / NANOS_PER_SECOND, ten_years_sec);
    }
}
