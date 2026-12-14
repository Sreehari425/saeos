//! Kernel time services.
//!
//! PIT or Local APIC Timer ticks provide monotonic deadlines and scheduling quantum.
//! CMOS RTC reads provide wall-clock information only; they are never used for elapsed-time calculations.
//! TSC provides high-resolution timestamping and sub-microsecond calibration.

#[cfg(feature = "apic-timer")]
pub mod apic_timer;
mod calendar;
#[cfg(feature = "tsc")]
pub mod tsc;

#[cfg(feature = "tsc")]
use core::sync::atomic::AtomicBool;
use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(all(feature = "pit", not(feature = "apic-timer")))]
use crate::arch::x86_64::cpu;

#[cfg(all(feature = "pit", not(feature = "apic-timer")))]
const PIT_CHANNEL_0: u16 = 0x40;
#[cfg(all(feature = "pit", not(feature = "apic-timer")))]
const PIT_COMMAND: u16 = 0x43;
#[cfg(all(feature = "pit", not(feature = "apic-timer")))]
const PIT_BASE_HZ: u32 = 1_193_182;
pub const TICK_HZ: u32 = 1_000;
#[cfg(all(feature = "pit", not(feature = "apic-timer")))]
const PIT_DIVISOR: u16 = (PIT_BASE_HZ / TICK_HZ) as u16;

static TICKS: AtomicU64 = AtomicU64::new(0);
/// Unix time at boot in nanoseconds, initialized from the RTC on first use.
static BOOT_EPOCH_NS: AtomicU64 = AtomicU64::new(0);
/// Whether `now_ns` reads the TSC; chosen once when time is initialized so
/// the clock never changes source (and so never jumps).
#[cfg(feature = "tsc")]
static USE_TSC: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "tsc")]
static TSC_BASE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtcTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

pub fn init() {
    // Program PIT Channel 0 only when the APIC Timer is NOT active.
    // When apic-timer is enabled the LAPIC Timer drives system ticks and
    // PIT Channel 0 must stay idle. PIT Channel 2 (used by tsc::init for
    // calibration) is independent and is still used regardless.
    #[cfg(all(feature = "pit", not(feature = "apic-timer")))]
    unsafe {
        // Channel 0, low byte then high byte, mode 2 rate generator, binary
        // mode. Mode 2 gives the IOAPIC one terminal-count pulse per period.
        cpu::outb(PIT_COMMAND, 0x34);
        cpu::outb(PIT_CHANNEL_0, PIT_DIVISOR as u8);
        cpu::outb(PIT_CHANNEL_0, (PIT_DIVISOR >> 8) as u8);
    }

    #[cfg(feature = "tsc")]
    {
        tsc::init();
        if tsc::frequency_hz() != 0 {
            TSC_BASE.store(tsc::read(), Ordering::Relaxed);
            USE_TSC.store(true, Ordering::Release);
        }
    }

    #[cfg(feature = "apic-timer")]
    {
        let _ = apic_timer::init();
    }
}

pub fn on_timer_interrupt() {
    let next = TICKS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    crate::vdso::update_ticks_ns(next.saturating_mul(1_000_000_000 / TICK_HZ as u64));
}

/// Tick-resolution monotonic nanoseconds (for coarse clocks and tick fallback).
pub fn ticks_ns() -> u64 {
    ticks().saturating_mul(1_000_000_000 / TICK_HZ as u64)
}

/// Whether `now_ns` uses the calibrated TSC.
pub fn use_tsc() -> bool {
    #[cfg(feature = "tsc")]
    {
        USE_TSC.load(Ordering::Acquire)
    }
    #[cfg(not(feature = "tsc"))]
    {
        false
    }
}

/// Initial TSC cycle count recorded at time initialization.
pub fn tsc_base() -> u64 {
    #[cfg(feature = "tsc")]
    {
        TSC_BASE.load(Ordering::Relaxed)
    }
    #[cfg(not(feature = "tsc"))]
    {
        0
    }
}

/// Cached boot Unix epoch in nanoseconds, or `0` if not yet initialized / no RTC.
pub fn boot_epoch_ns() -> u64 {
    BOOT_EPOCH_NS.load(Ordering::Acquire)
}

/// Monotonic nanoseconds since time initialization, for CPU accounting:
/// the calibrated TSC when available (sub-tick precision), otherwise the
/// tick count.
pub fn now_ns() -> u64 {
    #[cfg(feature = "tsc")]
    if USE_TSC.load(Ordering::Acquire) {
        let cycles = tsc::read().saturating_sub(TSC_BASE.load(Ordering::Relaxed));
        return tsc::cycles_to_nanos(cycles);
    }
    ticks_ns()
}

/// Nanoseconds since the Unix epoch, if the RTC is available.
pub fn realtime_ns() -> Option<u64> {
    let mut epoch = BOOT_EPOCH_NS.load(Ordering::Acquire);
    if epoch == 0 {
        let rtc = read_rtc()?;
        let seconds = calendar::unix_seconds(
            i64::from(rtc.year),
            u32::from(rtc.month),
            u32::from(rtc.day),
            u32::from(rtc.hour),
            u32::from(rtc.minute),
            u32::from(rtc.second),
        );
        epoch = u64::try_from(seconds)
            .ok()?
            .saturating_mul(1_000_000_000)
            .saturating_sub(now_ns())
            .max(1);
        match BOOT_EPOCH_NS.compare_exchange(0, epoch, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => crate::vdso::sync_timekeeping(),
            Err(existing) => epoch = existing,
        }
    }
    Some(epoch.saturating_add(now_ns()))
}

/// Coarse (tick-resolution) nanoseconds since the Unix epoch, if the RTC is available.
pub fn realtime_coarse_ns() -> Option<u64> {
    let mut epoch = BOOT_EPOCH_NS.load(Ordering::Acquire);
    if epoch == 0 {
        let _ = realtime_ns()?;
        epoch = BOOT_EPOCH_NS.load(Ordering::Acquire);
    }
    Some(epoch.saturating_add(ticks_ns()))
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Acquire)
}

/// Consumed by the timer interrupt: true if `request_reschedule` was called
/// on this CPU since the last tick.
pub fn take_reschedule_request() -> bool {
    crate::arch::x86_64::percpu::current()
        .need_reschedule
        .swap(false, Ordering::AcqRel)
}

pub fn request_reschedule() {
    crate::arch::x86_64::percpu::current()
        .need_reschedule
        .store(true, Ordering::Release);
}

pub fn uptime_ms() -> Option<u64> {
    #[cfg(any(feature = "pit", feature = "apic-timer"))]
    {
        Some(TICKS.load(Ordering::Relaxed).saturating_mul(1_000) / TICK_HZ as u64)
    }
    #[cfg(not(any(feature = "pit", feature = "apic-timer")))]
    None
}

#[cfg(feature = "rtc")]
mod rtc {
    use super::RtcTime;
    use crate::arch::x86_64::cpu;

    const CMOS_INDEX: u16 = 0x70;
    const CMOS_DATA: u16 = 0x71;
    const STATUS_A: u8 = 0x0A;
    const STATUS_B: u8 = 0x0B;
    const STATUS_A_UIP: u8 = 1 << 7;
    const STATUS_B_24_HOUR: u8 = 1 << 1;
    const STATUS_B_BINARY: u8 = 1 << 2;

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct RawRtc {
        second: u8,
        minute: u8,
        hour: u8,
        day: u8,
        month: u8,
        year: u8,
        status_b: u8,
    }

    unsafe fn read_register(register: u8) -> u8 {
        unsafe {
            // Keep NMI disabled while selecting and reading a CMOS register.
            cpu::outb(CMOS_INDEX, register | 0x80);
            cpu::inb(CMOS_DATA)
        }
    }

    fn wait_for_update() -> bool {
        for _ in 0..100_000 {
            if unsafe { read_register(STATUS_A) } & STATUS_A_UIP == 0 {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }

    fn read_raw() -> Option<RawRtc> {
        if !wait_for_update() {
            unsafe { cpu::outb(CMOS_INDEX, 0) };
            return None;
        }
        let raw = RawRtc {
            second: unsafe { read_register(0x00) },
            minute: unsafe { read_register(0x02) },
            hour: unsafe { read_register(0x04) },
            day: unsafe { read_register(0x07) },
            month: unsafe { read_register(0x08) },
            year: unsafe { read_register(0x09) },
            status_b: unsafe { read_register(STATUS_B) },
        };
        unsafe { cpu::outb(CMOS_INDEX, 0) };
        Some(raw)
    }

    fn bcd(value: u8) -> u8 {
        (value & 0x0F) + ((value >> 4) * 10)
    }

    fn convert(raw: RawRtc) -> RtcTime {
        let binary = raw.status_b & STATUS_B_BINARY != 0;
        let decode = |value| if binary { value } else { bcd(value) };
        let mut hour = decode(raw.hour & 0x7F);
        if raw.status_b & STATUS_B_24_HOUR == 0 && raw.hour & 0x80 != 0 {
            hour = if hour == 12 { 0 } else { hour + 12 };
        }
        RtcTime {
            year: 2000 + decode(raw.year) as u16,
            month: decode(raw.month),
            day: decode(raw.day),
            hour,
            minute: decode(raw.minute),
            second: decode(raw.second),
        }
    }

    pub fn read() -> Option<RtcTime> {
        for _ in 0..4 {
            let first = read_raw()?;
            let second = read_raw()?;
            if first == second {
                return Some(convert(first));
            }
        }
        None
    }
}

#[cfg(feature = "rtc")]
pub fn read_rtc() -> Option<RtcTime> {
    // The CMOS index and data ports are shared across CPUs.
    static LOCK: crate::sync::SpinMutex<()> = crate::sync::SpinMutex::new(());
    let _guard = LOCK.lock();
    rtc::read()
}

#[cfg(not(feature = "rtc"))]
pub fn read_rtc() -> Option<RtcTime> {
    None
}
