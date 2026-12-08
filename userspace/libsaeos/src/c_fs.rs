//! C descriptor, directory, and timestamp interfaces.

use crate::c::{c_result, close, free, malloc, open};
use crate::errno::{Errno, set_errno};
use crate::raw::{self, nr};
use core::ffi::{c_char, c_int, c_long, c_void};

#[unsafe(no_mangle)]
pub extern "C" fn lseek(fd: c_int, offset: c_long, whence: c_int) -> c_long {
    c_result(raw::lseek(fd as u32, offset, whence as u32)) as c_long
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn stat(path: *const c_char, output: *mut c_void) -> c_int {
    c_result(unsafe { raw::syscall3(nr::STAT, path as u64, output as u64, 0) }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn lstat(path: *const c_char, output: *mut c_void) -> c_int {
    // SaeOS's VFS has no symbolic links, so both calls see the same object.
    unsafe { stat(path, output) }
}

#[unsafe(no_mangle)]
pub extern "C" fn umask(mask: u32) -> u32 {
    unsafe { raw::syscall3(nr::UMASK, mask.into(), 0, 0) as u32 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fstat(fd: c_int, output: *mut c_void) -> c_int {
    c_result(unsafe { raw::syscall3(nr::FSTAT, fd as u64, output as u64, 0) }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn access(path: *const c_char, mode: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::ACCESS, path as u64, mode as u64, 0) }) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn ftruncate(fd: c_int, size: c_long) -> c_int {
    c_result(unsafe { raw::syscall3(nr::FTRUNCATE, fd as u64, size as u64, 0) }) as c_int
}

pub(crate) fn descriptor_flags(fd: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::FCNTL, fd as u64, 3, 0) }) as c_int
}

pub(crate) fn set_append(fd: c_int, flags: c_int) -> bool {
    c_result(unsafe { raw::syscall3(nr::FCNTL, fd as u64, 4, flags as u64 | 0o2000) }) == 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkdir(path: *const c_char, mode: u32) -> c_int {
    c_result(unsafe { raw::syscall3(nr::MKDIR, path as u64, mode.into(), 0) }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn chmod(path: *const c_char, mode: u32) -> c_int {
    c_result(unsafe { raw::syscall3(nr::CHMOD, path as u64, mode.into(), 0) }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn unlink(path: *const c_char) -> c_int {
    c_result(unsafe { raw::syscall3(nr::UNLINK, path as u64, 0, 0) }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rmdir(path: *const c_char) -> c_int {
    c_result(unsafe { raw::syscall3(nr::RMDIR, path as u64, 0, 0) }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rename(old: *const c_char, new: *const c_char) -> c_int {
    c_result(unsafe { raw::syscall3(nr::RENAME, old as u64, new as u64, 0) }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remove(path: *const c_char) -> c_int {
    let result = unsafe { unlink(path) };
    if result == -1 && crate::errno::errno() == Errno::EISDIR {
        unsafe { rmdir(path) }
    } else {
        result
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn chdir(path: *const c_char) -> c_int {
    c_result(unsafe { raw::syscall3(nr::CHDIR, path as u64, 0, 0) }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getcwd(output: *mut c_char, size: usize) -> *mut c_char {
    if c_result(unsafe { raw::syscall3(nr::GETCWD, output as u64, size as u64, 0) }) < 0 {
        core::ptr::null_mut()
    } else {
        output
    }
}

#[repr(C)]
pub struct Timespec {
    seconds: c_long,
    nanoseconds: c_long,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn clock_gettime(clock: c_int, output: *mut Timespec) -> c_int {
    c_result(unsafe { raw::syscall3(nr::CLOCK_GETTIME, clock as u64, output as u64, 0) }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn nanosleep(request: *const Timespec, remaining: *mut Timespec) -> c_int {
    c_result(unsafe { raw::syscall3(nr::NANOSLEEP, request as u64, remaining as u64, 0) }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn time(output: *mut c_long) -> c_long {
    let mut value = Timespec {
        seconds: 0,
        nanoseconds: 0,
    };
    if unsafe { clock_gettime(0, &mut value) } != 0 {
        return -1;
    }
    if !output.is_null() {
        unsafe { output.write(value.seconds) };
    }
    value.seconds
}

#[repr(C)]
pub struct Dirent {
    inode: u64,
    offset: i64,
    record_length: u16,
    kind: u8,
    name: [u8; 256],
}

pub struct Directory {
    fd: c_int,
    offset: usize,
    length: usize,
    buffer: [u8; 4096],
    entry: Dirent,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opendir(path: *const c_char) -> *mut Directory {
    let fd = unsafe { open(path, (raw::O_DIRECTORY | raw::O_CLOEXEC) as c_int, 0) };
    if fd < 0 {
        return core::ptr::null_mut();
    }
    let directory = malloc(size_of::<Directory>()).cast::<Directory>();
    if directory.is_null() {
        close(fd);
        return directory;
    }
    unsafe {
        directory.write(Directory {
            fd,
            offset: 0,
            length: 0,
            buffer: [0; 4096],
            entry: Dirent {
                inode: 0,
                offset: 0,
                record_length: 0,
                kind: 0,
                name: [0; 256],
            },
        });
    }
    directory
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn readdir(directory: *mut Directory) -> *mut Dirent {
    let directory = unsafe { &mut *directory };
    if directory.offset == directory.length {
        let count = c_result(raw::getdents64(directory.fd as u32, &mut directory.buffer));
        if count <= 0 {
            return core::ptr::null_mut();
        }
        directory.offset = 0;
        directory.length = count as usize;
    }
    let record = &directory.buffer[directory.offset..directory.length];
    let length = u16::from_le_bytes(record[16..18].try_into().unwrap()) as usize;
    let name = &record[19..length];
    let Some(name_end) = name
        .iter()
        .position(|&byte| byte == 0)
        .filter(|&end| end < 256)
    else {
        set_errno(Errno::ENAMETOOLONG);
        directory.offset += length;
        return core::ptr::null_mut();
    };
    directory.offset += length;
    directory.entry.inode = u64::from_le_bytes(record[..8].try_into().unwrap());
    directory.entry.offset = i64::from_le_bytes(record[8..16].try_into().unwrap());
    directory.entry.record_length = size_of::<Dirent>() as u16;
    directory.entry.kind = record[18];
    directory.entry.name[..=name_end].copy_from_slice(&name[..=name_end]);
    &mut directory.entry
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dirfd(directory: *mut Directory) -> c_int {
    unsafe { (*directory).fd }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rewinddir(directory: *mut Directory) {
    let directory = unsafe { &mut *directory };
    if lseek(directory.fd, 0, 0) >= 0 {
        directory.offset = 0;
        directory.length = 0;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn closedir(directory: *mut Directory) -> c_int {
    let result = close(unsafe { (*directory).fd });
    unsafe { free(directory.cast()) };
    result
}

#[repr(C)]
pub struct CalendarTime {
    second: c_int,
    minute: c_int,
    hour: c_int,
    day: c_int,
    month: c_int,
    year: c_int,
    weekday: c_int,
    year_day: c_int,
    daylight: c_int,
}

#[thread_local]
static mut CALENDAR_TIME: CalendarTime = CalendarTime {
    second: 0,
    minute: 0,
    hour: 0,
    day: 0,
    month: 0,
    year: 0,
    weekday: 0,
    year_day: 0,
    daylight: 0,
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gmtime_r(
    epoch: *const c_long,
    output: *mut CalendarTime,
) -> *mut CalendarTime {
    let epoch = unsafe { epoch.read() };
    let days = epoch.div_euclid(86400);
    let seconds = epoch.rem_euclid(86400);
    // Convert Gregorian 400-year eras starting on March 1. Each era has
    // 146097 days, with leap years at the boundaries of the four-year cycles.
    let march_days = days + 719468;
    let era = march_days.div_euclid(146097);
    let era_day = march_days.rem_euclid(146097);
    let era_year = (era_day - era_day / 1460 + era_day / 36524 - era_day / 146096) / 365;
    let march_day = era_day - (365 * era_year + era_year / 4 - era_year / 100);
    let march_month = (5 * march_day + 2) / 153;
    let day = march_day - (153 * march_month + 2) / 5 + 1;
    let month = (march_month + 2) % 12;
    let year = era * 400 + era_year + i64::from(month < 2);
    let Ok(tm_year) = c_int::try_from(year - 1900) else {
        set_errno(Errno::EOVERFLOW);
        return core::ptr::null_mut();
    };
    const MONTH_START: [i32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    unsafe {
        output.write(CalendarTime {
            second: (seconds % 60) as c_int,
            minute: (seconds / 60 % 60) as c_int,
            hour: (seconds / 3600) as c_int,
            day: day as c_int,
            month: month as c_int,
            year: tm_year,
            weekday: (days + 4).rem_euclid(7) as c_int,
            year_day: MONTH_START[month as usize] + day as c_int - 1
                + i32::from(leap && month >= 2),
            daylight: 0,
        });
    }
    output
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gmtime(epoch: *const c_long) -> *mut CalendarTime {
    unsafe { gmtime_r(epoch, &raw mut CALENDAR_TIME) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn localtime(epoch: *const c_long) -> *mut CalendarTime {
    // The SaeOS SDK uses UTC as its local timezone.
    unsafe { gmtime(epoch) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn localtime_r(
    epoch: *const c_long,
    output: *mut CalendarTime,
) -> *mut CalendarTime {
    unsafe { gmtime_r(epoch, output) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strftime(
    output: *mut c_char,
    capacity: usize,
    format: *const c_char,
    date: *const CalendarTime,
) -> usize {
    use alloc::format;
    let date = unsafe { &*date };
    let mut format = unsafe { crate::c::c_bytes(format) }.iter().copied();
    let mut offset = 0;
    let mut emit = |bytes: &[u8]| {
        if bytes.len() >= capacity.saturating_sub(offset) {
            return false;
        }
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                output.cast::<u8>().add(offset),
                bytes.len(),
            )
        };
        offset += bytes.len();
        true
    };
    while let Some(byte) = format.next() {
        if byte != b'%' {
            if !emit(&[byte]) {
                return 0;
            }
            continue;
        }
        let text = match format.next() {
            Some(b'%') => {
                if !emit(b"%") {
                    return 0;
                }
                continue;
            }
            Some(b'Y') => format!("{:04}", i64::from(date.year) + 1900),
            Some(b'y') => format!("{:02}", date.year.rem_euclid(100)),
            Some(b'm') => format!("{:02}", date.month + 1),
            Some(b'd') => format!("{:02}", date.day),
            Some(b'H') => format!("{:02}", date.hour),
            Some(b'M') => format!("{:02}", date.minute),
            Some(b'S') => format!("{:02}", date.second),
            Some(b'j') => format!("{:03}", date.year_day + 1),
            Some(b'w') => format!("{}", date.weekday),
            Some(b'F') => format!(
                "{:04}-{:02}-{:02}",
                i64::from(date.year) + 1900,
                date.month + 1,
                date.day
            ),
            Some(b'T') => format!("{:02}:{:02}:{:02}", date.hour, date.minute, date.second),
            Some(b'z') => {
                if !emit(b"+0000") {
                    return 0;
                }
                continue;
            }
            Some(b'Z') => {
                if !emit(b"UTC") {
                    return 0;
                }
                continue;
            }
            _ => return 0,
        };
        if !emit(text.as_bytes()) {
            return 0;
        }
    }
    if offset >= capacity {
        return 0;
    }
    unsafe { output.add(offset).write(0) };
    offset
}

#[repr(C)]
pub struct Timeval {
    seconds: c_long,
    microseconds: c_long,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gettimeofday(output: *mut Timeval, _timezone: *mut c_void) -> c_int {
    let mut stamp = Timespec {
        seconds: 0,
        nanoseconds: 0,
    };
    if unsafe { clock_gettime(0, &mut stamp) } != 0 {
        return -1;
    }
    if !output.is_null() {
        unsafe {
            output.write(Timeval {
                seconds: stamp.seconds,
                microseconds: stamp.nanoseconds / 1000,
            })
        };
    }
    0
}

#[thread_local]
static mut CTIME_TEXT: [u8; 26] = [0; 26];

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ctime(epoch: *const c_long) -> *mut c_char {
    use alloc::format;
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let date = unsafe { localtime(epoch) };
    if date.is_null() {
        return core::ptr::null_mut();
    }
    let date = unsafe { &*date };
    let year = i64::from(date.year) + 1900;
    if !(0..=9999).contains(&year) {
        set_errno(Errno::EOVERFLOW);
        return core::ptr::null_mut();
    }
    let text = format!(
        "{} {} {:2} {:02}:{:02}:{:02} {year:04}\n",
        WEEKDAYS[date.weekday as usize],
        MONTHS[date.month as usize],
        date.day,
        date.hour,
        date.minute,
        date.second
    );
    let output = (&raw mut CTIME_TEXT).cast::<u8>();
    unsafe { core::ptr::copy_nonoverlapping(text.as_ptr(), output, text.len()) };
    output.cast()
}
