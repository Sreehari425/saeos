//! SaeOS kernel-injected ELF64 vDSO (`saeos-vdso.so.1`).
//!
//! Inspired by Linux's `linux-vdso.so.1` mechanism (`AT_SYSINFO_EHDR` +
//! read-only `[vvar]` data page). Compiled at kernel build time into a
//! relocation-free PIC ELF64 shared object (1-2 pages, RX) and mapped into
//! every user address space immediately above the read-only `[vvar]` page.

#![no_std]
#![allow(clippy::missing_safety_doc)]

#[path = "../../shared/vdso-abi/src/lib.rs"]
mod abi;

use abi::{
    CLOCK_BOOTTIME, CLOCK_MODE_TICKS, CLOCK_MODE_TSC, CLOCK_MONOTONIC, CLOCK_MONOTONIC_COARSE,
    CLOCK_REALTIME, CLOCK_REALTIME_COARSE, NANOS_PER_SECOND, VVAR_FLAG_RDTSCP, VVAR_FLAG_REALTIME,
    VVAR_VERSION, VvarData, cycles_to_nanos,
};
use core::arch::asm;
use core::sync::atomic::Ordering;

const NR_CLOCK_GETTIME: u64 = 228;
const NR_GETCPU: u64 = 309;

#[repr(C)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

#[repr(C)]
pub struct Timeval {
    pub tv_sec: i64,
    pub tv_usec: i64,
}

#[repr(C)]
pub struct Timezone {
    pub tz_minuteswest: i32,
    pub tz_dsttime: i32,
}

/// Return a reference to the read-only `[vvar]` page mapped 4096 bytes below
/// this vDSO ELF header. Uses a hidden RIP-relative linker symbol so there is
/// no GOT entry and zero dynamic relocations.
#[inline(always)]
fn vvar() -> &'static VvarData {
    let ptr: *const VvarData;
    unsafe {
        asm!(
            "lea {out}, [rip + __saeos_vvar_page]",
            out = out(reg) ptr,
            options(pure, nomem, nostack, preserves_flags),
        );
        &*ptr
    }
}

#[inline(always)]
fn lfence() {
    unsafe {
        asm!("lfence", options(nomem, nostack, preserves_flags));
    }
}

#[inline(always)]
fn read_tsc(use_rdtscp: bool) -> u64 {
    let low: u32;
    let high: u32;
    unsafe {
        if use_rdtscp {
            asm!(
                "rdtscp",
                out("eax") low,
                out("edx") high,
                out("ecx") _,
                options(nomem, nostack, preserves_flags),
            );
        } else {
            asm!(
                "lfence",
                "rdtsc",
                out("eax") low,
                out("edx") high,
                options(nomem, nostack, preserves_flags),
            );
        }
    }
    ((high as u64) << 32) | (low as u64)
}

#[inline(never)]
unsafe fn sys_clock_gettime(clk_id: i32, tp: *mut Timespec) -> i64 {
    let ret: i64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") NR_CLOCK_GETTIME => ret,
            in("rdi") clk_id as i64 as u64,
            in("rsi") tp as u64,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(never)]
unsafe fn sys_getcpu(cpu: *mut u32, node: *mut u32) -> i64 {
    let ret: i64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") NR_GETCPU => ret,
            in("rdi") cpu as u64,
            in("rsi") node as u64,
            in("rdx") 0u64,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    ret
}

/// Read monotonic or realtime nanoseconds from `[vvar]` under the seqlock.
/// Returns `None` if the requested clock cannot be satisfied in userspace and
/// should fall back to the kernel syscall.
#[inline(always)]
fn read_clock_ns(clk_id: i32) -> Option<u64> {
    let data = vvar();
    let (want_realtime, want_coarse) = match clk_id {
        CLOCK_MONOTONIC | CLOCK_BOOTTIME => (false, false),
        CLOCK_REALTIME => (true, false),
        CLOCK_MONOTONIC_COARSE => (false, true),
        CLOCK_REALTIME_COARSE => (true, true),
        _ => return None,
    };

    loop {
        let seq1 = data.seq.load(Ordering::Acquire);
        if seq1 & 1 != 0 {
            core::hint::spin_loop();
            continue;
        }

        if data.version != VVAR_VERSION {
            return None;
        }

        let clock_mode = data.clock_mode;
        let flags = data.flags;
        let boot_epoch_ns = data.boot_epoch_ns;

        if want_realtime && (flags & VVAR_FLAG_REALTIME == 0 || boot_epoch_ns == 0) {
            return None;
        }

        let mono_ns = if want_coarse || clock_mode == CLOCK_MODE_TICKS {
            if clock_mode == 0 {
                return None;
            }
            data.ticks_ns.load(Ordering::Acquire)
        } else if clock_mode == CLOCK_MODE_TSC {
            let tsc_base = data.tsc_base;
            let tsc_mult = data.tsc_mult;
            let tsc_shift = data.tsc_shift;
            if tsc_mult == 0 || tsc_shift >= 64 {
                return None;
            }
            let tsc = read_tsc(flags & VVAR_FLAG_RDTSCP != 0);
            let delta = tsc.saturating_sub(tsc_base);
            cycles_to_nanos(delta, tsc_mult, tsc_shift)
        } else {
            return None;
        };

        lfence();
        let seq2 = data.seq.load(Ordering::Acquire);
        if seq1 == seq2 {
            return Some(if want_realtime {
                boot_epoch_ns.saturating_add(mono_ns)
            } else {
                mono_ns
            });
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __vdso_clock_gettime(clk_id: i32, tp: *mut Timespec) -> i64 {
    if tp.is_null() {
        return unsafe { sys_clock_gettime(clk_id, tp) };
    }
    if let Some(ns) = read_clock_ns(clk_id) {
        unsafe {
            tp.write(Timespec {
                tv_sec: (ns / NANOS_PER_SECOND) as i64,
                tv_nsec: (ns % NANOS_PER_SECOND) as i64,
            });
        }
        return 0;
    }
    unsafe { sys_clock_gettime(clk_id, tp) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __vdso_gettimeofday(tv: *mut Timeval, tz: *mut Timezone) -> i64 {
    if !tz.is_null() {
        unsafe {
            tz.write(Timezone {
                tz_minuteswest: 0,
                tz_dsttime: 0,
            });
        }
    }
    if tv.is_null() {
        return 0;
    }
    if let Some(ns) = read_clock_ns(CLOCK_REALTIME) {
        unsafe {
            tv.write(Timeval {
                tv_sec: (ns / NANOS_PER_SECOND) as i64,
                tv_usec: ((ns % NANOS_PER_SECOND) / 1_000) as i64,
            });
        }
        return 0;
    }
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let ret = unsafe { sys_clock_gettime(CLOCK_REALTIME, &raw mut ts) };
    if ret != 0 {
        return ret;
    }
    unsafe {
        tv.write(Timeval {
            tv_sec: ts.tv_sec,
            tv_usec: ts.tv_nsec / 1_000,
        });
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __vdso_time(tloc: *mut i64) -> i64 {
    let sec = if let Some(ns) = read_clock_ns(CLOCK_REALTIME) {
        (ns / NANOS_PER_SECOND) as i64
    } else {
        let mut ts = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let ret = unsafe { sys_clock_gettime(CLOCK_REALTIME, &raw mut ts) };
        if ret != 0 {
            return ret;
        }
        ts.tv_sec
    };
    if !tloc.is_null() {
        unsafe {
            tloc.write(sec);
        }
    }
    sec
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __vdso_getcpu(cpu: *mut u32, node: *mut u32, _unused: *mut u8) -> i64 {
    let data = vvar();
    if data.version == VVAR_VERSION && (data.flags & VVAR_FLAG_RDTSCP != 0) {
        let aux: u32;
        unsafe {
            asm!(
                "rdtscp",
                out("eax") _,
                out("edx") _,
                out("ecx") aux,
                options(nomem, nostack, preserves_flags),
            );
            if !cpu.is_null() {
                cpu.write(aux & 0x0fff);
            }
            if !node.is_null() {
                node.write((aux >> 12) & 0x0fff);
            }
        }
        return 0;
    }
    unsafe { sys_getcpu(cpu, node) }
}
