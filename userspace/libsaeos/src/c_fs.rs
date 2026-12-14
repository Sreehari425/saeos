//! C descriptor, directory, and timestamp interfaces.

use crate::c::{c_result, close, free, malloc, open_mode};
use crate::c_types::{
    F_GETFL, F_SETFL, O_APPEND, O_CLOEXEC, O_DIRECTORY, Stat, Timespec, clockid_t, ino_t, mode_t,
    off_t, suseconds_t, time_t,
};
use crate::errno::{Errno, set_errno};
use crate::raw::{self, nr};
use core::ffi::{c_char, c_int, c_uchar, c_ushort, c_void};
use saeos_c_api_macros::c_api;

#[c_api(header = "time.h")]
pub extern "C" fn clock() -> crate::c_types::clock_t {
    let mut time = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { clock_gettime(crate::c_types::CLOCK_PROCESS_CPUTIME_ID, &mut time) } != 0 {
        return -1;
    }
    time.tv_sec * crate::c_types::CLOCKS_PER_SEC + time.tv_nsec / 1000
}

#[c_api(header = "time.h")]
pub extern "C" fn tzset() {}

#[c_api(header = "time.h")]
pub unsafe extern "C" fn mktime(input: *mut CalendarTime) -> time_t {
    unsafe { timegm(input) }
}

#[c_api(header = "time.h")]
pub extern "C" fn difftime(end: time_t, start: time_t) -> f64 {
    (i128::from(end) - i128::from(start)) as f64
}

#[c_api(header = "unistd.h")]
pub extern "C" fn lseek(fd: c_int, offset: off_t, whence: c_int) -> off_t {
    c_result(raw::lseek(fd as u32, offset, whence as u32)) as off_t
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn pread(
    fd: c_int,
    buffer: *mut core::ffi::c_void,
    count: usize,
    offset: off_t,
) -> crate::c_types::ssize_t {
    c_result(unsafe {
        raw::syscall6(
            nr::PREAD64,
            [fd as u64, buffer as u64, count as u64, offset as u64, 0, 0],
        )
    }) as _
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn pwrite(
    fd: c_int,
    buffer: *const core::ffi::c_void,
    count: usize,
    offset: off_t,
) -> crate::c_types::ssize_t {
    c_result(unsafe {
        raw::syscall6(
            nr::PWRITE64,
            [fd as u64, buffer as u64, count as u64, offset as u64, 0, 0],
        )
    }) as _
}

#[c_api(header = "sys/stat.h")]
pub unsafe extern "C" fn stat(path: *const c_char, output: *mut Stat) -> c_int {
    c_result(unsafe { raw::syscall3(nr::STAT, path as u64, output as u64, 0) }) as c_int
}

#[c_api(header = "sys/stat.h")]
pub unsafe extern "C" fn lstat(path: *const c_char, output: *mut Stat) -> c_int {
    c_result(unsafe { raw::syscall3(nr::LSTAT, path as u64, output as u64, 0) }) as c_int
}

#[c_api(header = "sys/stat.h")]
pub extern "C" fn umask(mask: mode_t) -> mode_t {
    unsafe { raw::syscall3(nr::UMASK, mask.into(), 0, 0) as mode_t }
}

#[c_api(header = "sys/stat.h")]
pub unsafe extern "C" fn fstat(fd: c_int, output: *mut Stat) -> c_int {
    c_result(unsafe { raw::syscall3(nr::FSTAT, fd as u64, output as u64, 0) }) as c_int
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn access(path: *const c_char, mode: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::ACCESS, path as u64, mode as u64, 0) }) as c_int
}

#[c_api(header = "unistd.h")]
pub extern "C" fn ftruncate(fd: c_int, size: off_t) -> c_int {
    c_result(unsafe { raw::syscall3(nr::FTRUNCATE, fd as u64, size as u64, 0) }) as c_int
}

pub(crate) fn descriptor_flags(fd: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::FCNTL, fd as u64, F_GETFL as u64, 0) }) as c_int
}

pub(crate) fn set_append(fd: c_int, flags: c_int) -> bool {
    c_result(unsafe {
        raw::syscall3(
            nr::FCNTL,
            fd as u64,
            F_SETFL as u64,
            (flags | O_APPEND) as u64,
        )
    }) == 0
}

#[c_api(header = "sys/stat.h")]
pub unsafe extern "C" fn mkdir(path: *const c_char, mode: mode_t) -> c_int {
    c_result(unsafe { raw::syscall3(nr::MKDIR, path as u64, mode.into(), 0) }) as c_int
}

#[c_api(header = "sys/stat.h")]
pub unsafe extern "C" fn chmod(path: *const c_char, mode: mode_t) -> c_int {
    c_result(unsafe { raw::syscall3(nr::CHMOD, path as u64, mode.into(), 0) }) as c_int
}

#[c_api(header = "sys/stat.h")]
pub extern "C" fn fchmod(fd: c_int, mode: mode_t) -> c_int {
    c_result(unsafe { raw::syscall3(nr::FCHMOD, fd as u64, u64::from(mode), 0) }) as c_int
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn unlink(path: *const c_char) -> c_int {
    c_result(unsafe { raw::syscall3(nr::UNLINK, path as u64, 0, 0) }) as c_int
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn rmdir(path: *const c_char) -> c_int {
    c_result(unsafe { raw::syscall3(nr::RMDIR, path as u64, 0, 0) }) as c_int
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn rename(old: *const c_char, new: *const c_char) -> c_int {
    c_result(unsafe { raw::syscall3(nr::RENAME, old as u64, new as u64, 0) }) as c_int
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn remove(path: *const c_char) -> c_int {
    let result = unsafe { unlink(path) };
    if result == -1 && crate::errno::errno() == Errno::EISDIR {
        unsafe { rmdir(path) }
    } else {
        result
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn chdir(path: *const c_char) -> c_int {
    c_result(unsafe { raw::syscall3(nr::CHDIR, path as u64, 0, 0) }) as c_int
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn getcwd(output: *mut c_char, size: usize) -> *mut c_char {
    if !output.is_null() {
        if size == 0 {
            set_errno(Errno::EINVAL);
            return core::ptr::null_mut();
        }
        let result = unsafe { raw::syscall3(nr::GETCWD, output as u64, size as u64, 0) };
        return if c_result(result) < 0 {
            core::ptr::null_mut()
        } else {
            output
        };
    }

    // GNU getcwd(NULL, 0) grows a malloc-owned buffer until the path fits.
    let mut capacity = if size == 0 { 256 } else { size };
    loop {
        let buffer = malloc(capacity).cast::<c_char>();
        if buffer.is_null() {
            return buffer;
        }
        let result = unsafe { raw::syscall3(nr::GETCWD, buffer as u64, capacity as u64, 0) };
        if result >= 0 {
            return buffer;
        }
        unsafe { free(buffer.cast()) };
        if size != 0 || result != -i64::from(Errno::ERANGE.0) {
            c_result(result);
            return core::ptr::null_mut();
        }
        let Some(next) = capacity.checked_mul(2) else {
            set_errno(Errno::ENOMEM);
            return core::ptr::null_mut();
        };
        capacity = next;
    }
}

#[c_api(header = "time.h")]
pub unsafe extern "C" fn clock_gettime(clock: clockid_t, output: *mut Timespec) -> c_int {
    let ret = unsafe {
        crate::vdso::clock_gettime(clock, output.cast())
            .unwrap_or_else(|| raw::syscall3(nr::CLOCK_GETTIME, clock as u64, output as u64, 0))
    };
    c_result(ret) as c_int
}

#[c_api(header = "time.h")]
pub unsafe extern "C" fn nanosleep(request: *const Timespec, remaining: *mut Timespec) -> c_int {
    c_result(unsafe { raw::syscall3(nr::NANOSLEEP, request as u64, remaining as u64, 0) }) as c_int
}

#[c_api(header = "time.h")]
pub unsafe extern "C" fn time(output: *mut time_t) -> time_t {
    if let Some(ret) = unsafe { crate::vdso::time(output) } {
        return c_result(ret) as time_t;
    }
    let mut value = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { clock_gettime(0, &mut value) } != 0 {
        return -1;
    }
    if !output.is_null() {
        unsafe { output.write(value.tv_sec) };
    }
    value.tv_sec
}

#[c_api(header = "dirent.h", name = "dirent")]
#[repr(C)]
pub struct Dirent {
    pub d_ino: ino_t,
    pub d_off: off_t,
    pub d_reclen: c_ushort,
    pub d_type: c_uchar,
    pub d_name: [c_char; 256],
}

#[c_api(header = "dirent.h", name = "DIR", opaque, struct_tag = "__saeos_dir")]
pub struct Directory {
    fd: c_int,
    offset: usize,
    length: usize,
    buffer: [u8; 4096],
    entry: Dirent,
}

pub(crate) fn directory_from_fd(fd: c_int) -> *mut Directory {
    let mut info = Stat {
        st_dev: 0,
        st_ino: 0,
        st_nlink: 0,
        st_mode: 0,
        st_uid: 0,
        st_gid: 0,
        __pad: 0,
        st_rdev: 0,
        st_size: 0,
        st_blksize: 0,
        st_blocks: 0,
        st_atim: Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        st_mtim: Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        st_ctim: Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        __reserved: [0; 3],
    };
    if unsafe { fstat(fd, &mut info) } != 0 {
        return core::ptr::null_mut();
    }
    if (info.st_mode & crate::c_types::S_IFMT) != crate::c_types::S_IFDIR {
        set_errno(Errno::ENOTDIR);
        return core::ptr::null_mut();
    }
    let directory = malloc(size_of::<Directory>()).cast::<Directory>();
    if directory.is_null() {
        return directory;
    }
    unsafe {
        directory.write(Directory {
            fd,
            offset: 0,
            length: 0,
            buffer: [0; 4096],
            entry: Dirent {
                d_ino: 0,
                d_off: 0,
                d_reclen: 0,
                d_type: 0,
                d_name: [0; 256],
            },
        });
    }
    directory
}

#[c_api(header = "dirent.h")]
pub unsafe extern "C" fn opendir(path: *const c_char) -> *mut Directory {
    let fd = unsafe { open_mode(path, O_DIRECTORY | O_CLOEXEC, 0) };
    if fd < 0 {
        return core::ptr::null_mut();
    }
    let directory = directory_from_fd(fd);
    if directory.is_null() {
        close(fd);
    }
    directory
}

#[c_api(header = "dirent.h")]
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
    directory.entry.d_ino = u64::from_le_bytes(record[..8].try_into().unwrap());
    directory.entry.d_off = i64::from_le_bytes(record[8..16].try_into().unwrap());
    directory.entry.d_reclen = size_of::<Dirent>() as c_ushort;
    directory.entry.d_type = record[18];
    for (dst, &src) in directory.entry.d_name[..=name_end]
        .iter_mut()
        .zip(&name[..=name_end])
    {
        *dst = src as c_char;
    }
    &mut directory.entry
}

#[c_api(header = "dirent.h")]
pub unsafe extern "C" fn dirfd(directory: *mut Directory) -> c_int {
    unsafe { (*directory).fd }
}

#[c_api(header = "dirent.h")]
pub unsafe extern "C" fn rewinddir(directory: *mut Directory) {
    let directory = unsafe { &mut *directory };
    if lseek(directory.fd, 0, 0) >= 0 {
        directory.offset = 0;
        directory.length = 0;
    }
}

#[c_api(header = "dirent.h")]
pub unsafe extern "C" fn closedir(directory: *mut Directory) -> c_int {
    let result = close(unsafe { (*directory).fd });
    unsafe { free(directory.cast()) };
    result
}

#[c_api(header = "time.h", name = "tm")]
#[repr(C)]
pub struct CalendarTime {
    pub tm_sec: c_int,
    pub tm_min: c_int,
    pub tm_hour: c_int,
    pub tm_mday: c_int,
    pub tm_mon: c_int,
    pub tm_year: c_int,
    pub tm_wday: c_int,
    pub tm_yday: c_int,
    pub tm_isdst: c_int,
}

#[thread_local]
static mut CALENDAR_TIME: CalendarTime = CalendarTime {
    tm_sec: 0,
    tm_min: 0,
    tm_hour: 0,
    tm_mday: 0,
    tm_mon: 0,
    tm_year: 0,
    tm_wday: 0,
    tm_yday: 0,
    tm_isdst: 0,
};

#[c_api(header = "time.h")]
pub unsafe extern "C" fn gmtime_r(
    epoch: *const time_t,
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
            tm_sec: (seconds % 60) as c_int,
            tm_min: (seconds / 60 % 60) as c_int,
            tm_hour: (seconds / 3600) as c_int,
            tm_mday: day as c_int,
            tm_mon: month as c_int,
            tm_year,
            tm_wday: (days + 4).rem_euclid(7) as c_int,
            tm_yday: MONTH_START[month as usize] + day as c_int - 1 + i32::from(leap && month >= 2),
            tm_isdst: 0,
        });
    }
    output
}

/// Convert a UTC broken-down time, normalizing fields as gmtime_r does.
#[c_api(header = "time.h")]
pub unsafe extern "C" fn timegm(input: *mut CalendarTime) -> time_t {
    let t = unsafe { &*input };
    let months = i64::from(t.tm_mon);
    let year = i64::from(t.tm_year) + 1900 + months.div_euclid(12);
    let month = months.rem_euclid(12) + 1;
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let ey = y.rem_euclid(400);
    let m = month + if month > 2 { -3 } else { 9 };
    let days =
        era * 146097 + ey * 365 + ey / 4 - ey / 100 + (153 * m + 2) / 5 + i64::from(t.tm_mday)
            - 1
            - 719468;
    let epoch =
        days * 86400 + i64::from(t.tm_hour) * 3600 + i64::from(t.tm_min) * 60 + i64::from(t.tm_sec);
    if unsafe { gmtime_r(&epoch, input) }.is_null() {
        -1
    } else {
        epoch
    }
}

#[c_api(header = "time.h")]
pub unsafe extern "C" fn gmtime(epoch: *const time_t) -> *mut CalendarTime {
    unsafe { gmtime_r(epoch, &raw mut CALENDAR_TIME) }
}

#[c_api(header = "time.h")]
pub unsafe extern "C" fn localtime(epoch: *const time_t) -> *mut CalendarTime {
    // The SaeOS SDK uses UTC as its local timezone.
    unsafe { gmtime(epoch) }
}

#[c_api(header = "time.h")]
pub unsafe extern "C" fn localtime_r(
    epoch: *const time_t,
    output: *mut CalendarTime,
) -> *mut CalendarTime {
    unsafe { gmtime_r(epoch, output) }
}

#[c_api(header = "time.h")]
pub unsafe extern "C" fn strftime(
    output: *mut c_char,
    capacity: usize,
    format: *const c_char,
    date: *const CalendarTime,
) -> usize {
    use alloc::format;
    let date = unsafe { &*date };
    const WEEKDAY: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTH: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let weekday = WEEKDAY.get(date.tm_wday as usize).copied().unwrap_or("???");
    let month = MONTH.get(date.tm_mon as usize).copied().unwrap_or("???");
    let year = i64::from(date.tm_year) + 1900;
    let hour12 = (date.tm_hour + 11).rem_euclid(12) + 1;
    let am_pm = if date.tm_hour < 12 { "AM" } else { "PM" };
    let iso_weekday = (date.tm_wday + 6).rem_euclid(7) + 1;
    let thursday = date.tm_yday + 4 - iso_weekday;
    let year_days = |y: i64| 365 + i32::from(y % 4 == 0 && (y % 100 != 0 || y % 400 == 0));
    let (iso_year, iso_week) = if thursday < 0 {
        (year - 1, (thursday + year_days(year - 1)).div_euclid(7) + 1)
    } else if thursday >= year_days(year) {
        (year + 1, 1)
    } else {
        (year, thursday / 7 + 1)
    };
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
        let mut conversion = format.next();
        if matches!(conversion, Some(b'E' | b'O')) {
            conversion = format.next();
        }
        let text = match conversion {
            Some(b'a') => format!("{}", &weekday[..3]),
            Some(b'A') => format!("{weekday}"),
            Some(b'b' | b'h') => format!("{}", &month[..3]),
            Some(b'B') => format!("{month}"),
            Some(b'C') => format!("{:02}", year.div_euclid(100)),
            Some(b'D' | b'x') => format!(
                "{:02}/{:02}/{:02}",
                date.tm_mon + 1,
                date.tm_mday,
                year.rem_euclid(100)
            ),
            Some(b'e') => format!("{:2}", date.tm_mday),
            Some(b'G') => format!("{iso_year:04}"),
            Some(b'g') => format!("{:02}", iso_year.rem_euclid(100)),
            Some(b'I') => format!("{hour12:02}"),
            Some(b'n') => format!("\n"),
            Some(b'p') => format!("{am_pm}"),
            Some(b'R') => format!("{:02}:{:02}", date.tm_hour, date.tm_min),
            Some(b'r') => format!("{hour12:02}:{:02}:{:02} {am_pm}", date.tm_min, date.tm_sec),
            Some(b't') => format!("\t"),
            Some(b'u') => format!("{iso_weekday}"),
            Some(b'U') => format!("{:02}", (date.tm_yday + 7 - date.tm_wday) / 7),
            Some(b'W') => format!("{:02}", (date.tm_yday + 8 - iso_weekday) / 7),
            Some(b'V') => format!("{iso_week:02}"),
            Some(b'c') => format!(
                "{} {} {:2} {:02}:{:02}:{:02} {year:04}",
                &weekday[..3],
                &month[..3],
                date.tm_mday,
                date.tm_hour,
                date.tm_min,
                date.tm_sec
            ),
            Some(b'%') => {
                if !emit(b"%") {
                    return 0;
                }
                continue;
            }
            Some(b'Y') => format!("{:04}", i64::from(date.tm_year) + 1900),
            Some(b'y') => format!("{:02}", date.tm_year.rem_euclid(100)),
            Some(b'm') => format!("{:02}", date.tm_mon + 1),
            Some(b'd') => format!("{:02}", date.tm_mday),
            Some(b'H') => format!("{:02}", date.tm_hour),
            Some(b'M') => format!("{:02}", date.tm_min),
            Some(b'S') => format!("{:02}", date.tm_sec),
            Some(b'j') => format!("{:03}", date.tm_yday + 1),
            Some(b'w') => format!("{}", date.tm_wday),
            Some(b'F') => format!(
                "{:04}-{:02}-{:02}",
                i64::from(date.tm_year) + 1900,
                date.tm_mon + 1,
                date.tm_mday
            ),
            Some(b'T' | b'X') => {
                format!("{:02}:{:02}:{:02}", date.tm_hour, date.tm_min, date.tm_sec)
            }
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

#[c_api(header = "sys/time.h", name = "timeval")]
#[repr(C)]
pub struct Timeval {
    pub tv_sec: time_t,
    pub tv_usec: suseconds_t,
}

#[c_api(header = "sys/time.h")]
pub unsafe extern "C" fn gettimeofday(output: *mut Timeval, timezone: *mut c_void) -> c_int {
    if let Some(ret) = unsafe { crate::vdso::gettimeofday(output.cast(), timezone) } {
        return c_result(ret) as c_int;
    }
    let mut stamp = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { clock_gettime(0, &mut stamp) } != 0 {
        return -1;
    }
    if !output.is_null() {
        unsafe {
            output.write(Timeval {
                tv_sec: stamp.tv_sec,
                tv_usec: stamp.tv_nsec / 1000,
            })
        };
    }
    0
}

#[thread_local]
static mut CTIME_TEXT: [u8; 26] = [0; 26];

#[c_api(header = "time.h")]
pub unsafe extern "C" fn ctime(epoch: *const time_t) -> *mut c_char {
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
    let year = i64::from(date.tm_year) + 1900;
    if !(0..=9999).contains(&year) {
        set_errno(Errno::EOVERFLOW);
        return core::ptr::null_mut();
    }
    let text = format!(
        "{} {} {:2} {:02}:{:02}:{:02} {year:04}\n",
        WEEKDAYS[date.tm_wday as usize],
        MONTHS[date.tm_mon as usize],
        date.tm_mday,
        date.tm_hour,
        date.tm_min,
        date.tm_sec
    );
    let output = (&raw mut CTIME_TEXT).cast::<u8>();
    unsafe { core::ptr::copy_nonoverlapping(text.as_ptr(), output, text.len()) };
    output.cast()
}

#[c_api(header = "sys/mman.h")]
pub unsafe extern "C" fn mmap(
    hint: *mut core::ffi::c_void,
    length: usize,
    protection: c_int,
    flags: c_int,
    fd: c_int,
    offset: off_t,
) -> *mut core::ffi::c_void {
    let address = c_result(unsafe {
        raw::syscall6(
            nr::MMAP,
            [
                hint as u64,
                length as u64,
                protection as u64,
                flags as u64,
                fd as u64,
                offset as u64,
            ],
        )
    });
    core::ptr::with_exposed_provenance_mut(address as usize)
}

#[c_api(header = "sys/mman.h")]
pub unsafe extern "C" fn munmap(address: *mut core::ffi::c_void, length: usize) -> c_int {
    c_result(raw::munmap(address as u64, length as u64)) as c_int
}

#[c_api(header = "sys/mman.h")]
pub unsafe extern "C" fn mprotect(
    address: *mut core::ffi::c_void,
    length: usize,
    protection: c_int,
) -> c_int {
    c_result(raw::mprotect(
        address as u64,
        length as u64,
        protection as u64,
    )) as c_int
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn realpath(path: *const c_char, output: *mut c_char) -> *mut c_char {
    use alloc::string::String;
    use core::mem::MaybeUninit;
    use core::ptr;
    if path.is_null() {
        set_errno(Errno::EINVAL);
        return ptr::null_mut();
    }
    let bytes = unsafe { crate::c::c_bytes(path) };
    if bytes.is_empty() {
        set_errno(Errno::ENOENT);
        return ptr::null_mut();
    }
    let Ok(path_text) = core::str::from_utf8(bytes) else {
        set_errno(Errno::EINVAL);
        return ptr::null_mut();
    };
    let mut metadata = MaybeUninit::uninit();
    if unsafe { stat(path, metadata.as_mut_ptr()) } < 0 {
        return ptr::null_mut();
    }
    // The kernel already walked the path. SaeOS has no symbolic links, so
    // the absolute spelling only needs to fold dot components.
    let mut canonical = if bytes[0] == b'/' {
        String::new()
    } else {
        match crate::process::current_dir() {
            Ok(directory) => directory,
            Err(error) => {
                set_errno(error);
                return ptr::null_mut();
            }
        }
    };
    for component in path_text.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                if let Some(index) = canonical.rfind('/') {
                    canonical.truncate(index);
                }
            }
            _ => {
                if !canonical.ends_with('/') {
                    canonical.push('/');
                }
                canonical.push_str(component);
            }
        }
    }
    if canonical.is_empty() {
        canonical.push('/');
    }
    if canonical.len() >= 4096 {
        set_errno(Errno::ENAMETOOLONG);
        return ptr::null_mut();
    }
    let output: *mut c_char = if output.is_null() {
        malloc(canonical.len() + 1).cast()
    } else {
        output
    };
    if !output.is_null() {
        unsafe {
            ptr::copy_nonoverlapping(canonical.as_ptr().cast(), output, canonical.len());
            output.add(canonical.len()).write(0);
        }
    }
    output
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn readlink(
    path: *const c_char,
    buffer: *mut c_char,
    length: usize,
) -> crate::c_types::ssize_t {
    c_result(unsafe { raw::syscall3(nr::READLINK, path as u64, buffer as u64, length as u64) })
        as crate::c_types::ssize_t
}

#[c_api(header = "unistd.h")]
pub extern "C" fn fsync(fd: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::FSYNC, fd as u64, 0, 0) }) as c_int
}

#[c_api(header = "unistd.h")]
pub extern "C" fn fdatasync(fd: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::FDATASYNC, fd as u64, 0, 0) }) as c_int
}

#[c_api(header = "unistd.h")]
pub extern "C" fn sync() {
    let _ = unsafe { raw::syscall3(nr::SYNC, 0, 0, 0) };
}
