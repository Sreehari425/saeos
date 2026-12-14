//! Clocks and sleeping: `clock_gettime`, `nanosleep`, `clock_nanosleep`.
//!
//! | clock                  | source                                        |
//! |------------------------|-----------------------------------------------|
//! | `CLOCK_MONOTONIC` (1)  | nanoseconds since boot (TSC, else timer ticks)|
//! | `CLOCK_BOOTTIME` (7)   | the same: SaeOS never suspends                |
//! | `CLOCK_REALTIME` (0)   | the RTC at boot plus monotonic time; `EINVAL` without an RTC |
//!
//! A deadline already past returns at once. A deliverable signal can
//! interrupt a sleep, with the remaining duration returned for relative sleeps.
//! Pure: time comes from [`ProcessOps`], so the host model tests it.

use super::{Context, ProcessOps, UserMemory};
use crate::fs::Errno;

pub const CLOCK_REALTIME: u64 = 0;
pub const CLOCK_MONOTONIC: u64 = 1;
pub const CLOCK_PROCESS_CPUTIME_ID: u64 = 2;
pub const CLOCK_REALTIME_COARSE: u64 = 5;
pub const CLOCK_MONOTONIC_COARSE: u64 = 6;
pub const CLOCK_BOOTTIME: u64 = 7;
/// `clock_nanosleep` flag: `request` is an absolute time on the clock.
pub const TIMER_ABSTIME: u64 = 1;

const NANOS_PER_SECOND: u64 = 1_000_000_000;

/// `struct timespec { i64 tv_sec; i64 tv_nsec; }`.
pub fn encode_timespec(nanoseconds: u64) -> [u8; 16] {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&(nanoseconds / NANOS_PER_SECOND).to_le_bytes());
    bytes[8..].copy_from_slice(&(nanoseconds % NANOS_PER_SECOND).to_le_bytes());
    bytes
}

/// A `struct timespec` as nanoseconds; `EINVAL` for a negative time or
/// `tv_nsec` outside `0..1e9`, as Linux.
pub fn decode_timespec(bytes: &[u8; 16]) -> Result<u64, Errno> {
    let seconds = i64::from_le_bytes(bytes[..8].try_into().unwrap());
    let nanoseconds = i64::from_le_bytes(bytes[8..].try_into().unwrap());
    if seconds < 0 || !(0..NANOS_PER_SECOND as i64).contains(&nanoseconds) {
        return Err(Errno::EINVAL);
    }
    Ok((seconds as u64)
        .saturating_mul(NANOS_PER_SECOND)
        .saturating_add(nanoseconds as u64))
}

/// The clock's current time.
fn now(process: &dyn ProcessOps, clock: u64) -> Result<u64, Errno> {
    match clock {
        CLOCK_MONOTONIC | CLOCK_BOOTTIME => Ok(process.monotonic_ns()),
        CLOCK_MONOTONIC_COARSE => Ok(process.monotonic_coarse_ns()),
        CLOCK_REALTIME => process.realtime_ns().ok_or(Errno::EINVAL),
        CLOCK_REALTIME_COARSE => process.realtime_coarse_ns().ok_or(Errno::EINVAL),
        _ => Err(Errno::EINVAL),
    }
}

fn read_timespec<M: UserMemory>(context: &Context<M>, address: u64) -> Result<u64, Errno> {
    let mut bytes = [0u8; 16];
    context.memory.read(address, &mut bytes)?;
    decode_timespec(&bytes)
}

pub fn clock_gettime<M: UserMemory>(
    context: &Context<M>,
    clock: u64,
    address: u64,
) -> Result<u64, Errno> {
    let time = if clock == CLOCK_PROCESS_CPUTIME_ID {
        context.process.process_cpu_ns().ok_or(Errno::EINVAL)?
    } else {
        now(context.process, clock)?
    };
    context.memory.write(address, &encode_timespec(time))?;
    Ok(0)
}

pub fn clock_getres<M: UserMemory>(
    context: &Context<M>,
    clock: u64,
    address: u64,
) -> Result<u64, Errno> {
    if clock != CLOCK_PROCESS_CPUTIME_ID {
        let _ = now(context.process, clock)?;
    }
    if address != 0 {
        context.memory.write(address, &encode_timespec(1))?;
    }
    Ok(0)
}

fn sleep<M: UserMemory>(context: &Context<M>, deadline: u64, remainder: u64) -> Result<u64, Errno> {
    context.process.sleep_until_ns(deadline);
    let remaining = deadline.saturating_sub(context.process.monotonic_ns());
    if remaining == 0 {
        return Ok(0);
    }
    if remainder != 0 {
        context
            .memory
            .write(remainder, &encode_timespec(remaining))?;
    }
    Err(Errno::EINTR)
}

pub fn nanosleep<M: UserMemory>(
    context: &Context<M>,
    request: u64,
    remainder: u64,
) -> Result<u64, Errno> {
    let duration = read_timespec(context, request)?;
    let deadline = context.process.monotonic_ns().saturating_add(duration);
    sleep(context, deadline, remainder)
}

pub fn clock_nanosleep<M: UserMemory>(
    context: &Context<M>,
    clock: u64,
    flags: u64,
    request: u64,
    remainder: u64,
) -> Result<u64, Errno> {
    if flags & !TIMER_ABSTIME != 0 {
        return Err(Errno::EINVAL);
    }
    let value = read_timespec(context, request)?;
    let clock_now = now(context.process, clock)?;
    let monotonic_now = context.process.monotonic_ns();
    let (remaining, remainder) = if flags & TIMER_ABSTIME != 0 {
        (value.saturating_sub(clock_now), 0)
    } else {
        (value, remainder)
    };
    sleep(context, monotonic_now.saturating_add(remaining), remainder)
}
