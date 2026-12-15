//! Small POSIX/C additions needed by the native LLVM toolchain.

#![allow(clippy::missing_safety_doc)]

use crate::c_process::{Passwd, getpwnam};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use saeos_c_api_macros::c_api;

static RAND_STATE: AtomicU32 = AtomicU32::new(1);

#[c_api(header = "stdlib.h")]
pub extern "C" fn srand(seed: core::ffi::c_uint) {
    RAND_STATE.store(seed as u32, Ordering::Relaxed);
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn rand() -> c_int {
    let next = RAND_STATE
        .load(Ordering::Relaxed)
        .wrapping_mul(1_103_515_245)
        .wrapping_add(12345);
    RAND_STATE.store(next, Ordering::Relaxed);
    ((next >> 16) & 0x7fff) as c_int
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn srandom(seed: core::ffi::c_uint) {
    RAND_STATE.store(seed, Ordering::Relaxed);
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn random() -> core::ffi::c_long {
    let next = RAND_STATE
        .load(Ordering::Relaxed)
        .wrapping_mul(1_103_515_245)
        .wrapping_add(12345);
    RAND_STATE.store(next, Ordering::Relaxed);
    (next & 0x7fff_ffff) as core::ffi::c_long
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn _Exit(code: c_int) -> ! {
    crate::raw::exit_now(code)
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strtok_r(
    text: *mut c_char,
    delimiters: *const c_char,
    save: *mut *mut c_char,
) -> *mut c_char {
    let mut cursor = if text.is_null() {
        unsafe { *save }
    } else {
        text
    };
    if cursor.is_null() {
        return ptr::null_mut();
    }
    let is_delimiter = |byte: c_char| {
        let mut index = 0;
        loop {
            let candidate = unsafe { *delimiters.add(index) };
            if candidate == 0 {
                return false;
            }
            if candidate == byte {
                return true;
            }
            index += 1;
        }
    };
    while unsafe { *cursor } != 0 && is_delimiter(unsafe { *cursor }) {
        cursor = unsafe { cursor.add(1) };
    }
    if unsafe { *cursor } == 0 {
        unsafe { *save = ptr::null_mut() };
        return ptr::null_mut();
    }
    let start = cursor;
    while unsafe { *cursor } != 0 && !is_delimiter(unsafe { *cursor }) {
        cursor = unsafe { cursor.add(1) };
    }
    if unsafe { *cursor } == 0 {
        unsafe { *save = ptr::null_mut() };
    } else {
        unsafe {
            *cursor = 0;
            *save = cursor.add(1);
        }
    }
    start
}

static STRTOK_SAVE: core::sync::atomic::AtomicPtr<c_char> =
    core::sync::atomic::AtomicPtr::new(ptr::null_mut());

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strtok(text: *mut c_char, delimiters: *const c_char) -> *mut c_char {
    let mut save = STRTOK_SAVE.load(Ordering::Relaxed);
    let token = unsafe { strtok_r(text, delimiters, &mut save) };
    STRTOK_SAVE.store(save, Ordering::Relaxed);
    token
}

#[c_api(header = "pwd.h")]
pub unsafe extern "C" fn getpwnam_r(
    name: *const c_char,
    record: *mut Passwd,
    _buffer: *mut c_char,
    _size: usize,
    result: *mut *mut Passwd,
) -> c_int {
    let found = unsafe { getpwnam(name) };
    if found.is_null() {
        unsafe { *result = ptr::null_mut() };
        return 0;
    }
    unsafe {
        record.write(found.read());
        *result = record;
    }
    0
}

#[c_api(header = "sys/mman.h")]
pub unsafe extern "C" fn msync(address: *mut c_void, length: usize, flags: c_int) -> c_int {
    let r = unsafe {
        crate::raw::syscall3(
            crate::raw::nr::MSYNC,
            address as u64,
            length as u64,
            flags as u64,
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "sys/mman.h")]
pub unsafe extern "C" fn madvise(_address: *mut c_void, _length: usize, _advice: c_int) -> c_int {
    0
}

#[c_api(header = "unistd.h")]
pub extern "C" fn usleep(microseconds: core::ffi::c_uint) -> c_int {
    let request = crate::c_types::Timespec {
        tv_sec: i64::from(microseconds / 1_000_000),
        tv_nsec: i64::from(microseconds % 1_000_000) * 1000,
    };
    unsafe { crate::c_fs::nanosleep(&request, ptr::null_mut()) }
}

#[c_api(header = "unistd.h")]
pub extern "C" fn fchown(
    fd: c_int,
    owner: crate::c_types::uid_t,
    group: crate::c_types::gid_t,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall3(
            crate::raw::nr::FCHOWN,
            fd as i64 as u64,
            u64::from(owner),
            u64::from(group),
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn chown(
    path: *const c_char,
    owner: crate::c_types::uid_t,
    group: crate::c_types::gid_t,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall3(
            crate::raw::nr::CHOWN,
            path as u64,
            u64::from(owner),
            u64::from(group),
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn lchown(
    path: *const c_char,
    owner: crate::c_types::uid_t,
    group: crate::c_types::gid_t,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall3(
            crate::raw::nr::LCHOWN,
            path as u64,
            u64::from(owner),
            u64::from(group),
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn fchownat(
    dirfd: c_int,
    path: *const c_char,
    owner: crate::c_types::uid_t,
    group: crate::c_types::gid_t,
    flags: c_int,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall6(
            crate::raw::nr::FCHOWNAT,
            [
                dirfd as i64 as u64,
                path as u64,
                u64::from(owner),
                u64::from(group),
                flags as u64,
                0,
            ],
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "unistd.h")]
pub extern "C" fn fchdir(fd: c_int) -> c_int {
    let r = unsafe { crate::raw::syscall3(crate::raw::nr::FCHDIR, fd as i64 as u64, 0, 0) };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "pwd.h")]
pub unsafe extern "C" fn getpwuid_r(
    uid: crate::c_types::uid_t,
    record: *mut Passwd,
    _buffer: *mut c_char,
    _size: usize,
    result: *mut *mut Passwd,
) -> c_int {
    let found = crate::c_process::getpwuid(uid);
    if found.is_null() {
        unsafe { *result = ptr::null_mut() };
        return 0;
    }
    unsafe {
        record.write(found.read());
        *result = record;
    }
    0
}

#[c_api(header = "sys/utsname.h")]
pub unsafe extern "C" fn uname(info: *mut c_void) -> c_int {
    const FIELD: usize = 65;
    let values: [&[u8]; 5] = [b"SaeOS", b"saeos", b"0.1", b"saeos", b"x86_64"];
    let base = info.cast::<u8>();
    for (index, value) in values.iter().enumerate() {
        let field = unsafe { base.add(index * FIELD) };
        unsafe {
            ptr::write_bytes(field, 0, FIELD);
            ptr::copy_nonoverlapping(value.as_ptr(), field, value.len());
        }
    }
    0
}

// Exceptions are disabled in the native toolchain, but compiler-rt's
// `__gcc_personality_v0` still references these unwinder entry points.
#[unsafe(no_mangle)]
extern "C" fn _Unwind_GetIP(_context: *mut c_void) -> usize {
    0
}

#[unsafe(no_mangle)]
extern "C" fn _Unwind_SetIP(_context: *mut c_void, _value: usize) {}

#[unsafe(no_mangle)]
extern "C" fn _Unwind_SetGR(_context: *mut c_void, _index: c_int, _value: usize) {}

#[unsafe(no_mangle)]
extern "C" fn _Unwind_GetRegionStart(_context: *mut c_void) -> usize {
    0
}

#[unsafe(no_mangle)]
extern "C" fn _Unwind_GetLanguageSpecificData(_context: *mut c_void) -> *mut c_void {
    ptr::null_mut()
}

#[cfg(not(feature = "shared-libc"))]
#[unsafe(no_mangle)]
unsafe extern "C" fn __cxa_thread_atexit(
    handler: unsafe extern "C" fn(*mut c_void),
    argument: *mut c_void,
    dso: *mut c_void,
) -> c_int {
    unsafe extern "C" {
        fn __cxa_atexit(
            handler: unsafe extern "C" fn(*mut c_void),
            argument: *mut c_void,
            dso: *mut c_void,
        ) -> c_int;
    }
    unsafe { __cxa_atexit(handler, argument, dso) }
}

#[c_api(header = "fcntl.h")]
pub unsafe extern "C" fn openat(
    dirfd: c_int,
    path: *const c_char,
    flags: c_int,
    mut args: ...
) -> c_int {
    let mode: crate::c_types::mode_t = if (flags & crate::c_types::O_CREAT) != 0 {
        unsafe { args.next_arg::<crate::c_types::mode_t>() }
    } else {
        0
    };
    let r = unsafe {
        crate::raw::syscall6(
            crate::raw::nr::OPENAT,
            [
                dirfd as i64 as u64,
                path as u64,
                flags as u64,
                u64::from(mode),
                0,
                0,
            ],
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        r as c_int
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn unlinkat(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int {
    let r = unsafe {
        crate::raw::syscall3(
            crate::raw::nr::UNLINKAT,
            dirfd as i64 as u64,
            path as u64,
            flags as u64,
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "sys/stat.h")]
pub unsafe extern "C" fn fchmodat(
    dirfd: c_int,
    path: *const c_char,
    mode: crate::c_types::mode_t,
    flags: c_int,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall6(
            crate::raw::nr::FCHMODAT,
            [
                dirfd as i64 as u64,
                path as u64,
                u64::from(mode),
                flags as u64,
                0,
                0,
            ],
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "sys/stat.h")]
pub unsafe extern "C" fn fstatat(
    dirfd: c_int,
    path: *const c_char,
    output: *mut crate::c_types::Stat,
    flags: c_int,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall6(
            crate::raw::nr::NEWFSTATAT,
            [
                dirfd as i64 as u64,
                path as u64,
                output as u64,
                flags as u64,
                0,
                0,
            ],
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "sys/stat.h")]
pub unsafe extern "C" fn mkdirat(
    dirfd: c_int,
    path: *const c_char,
    mode: crate::c_types::mode_t,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall3(
            crate::raw::nr::MKDIRAT,
            dirfd as i64 as u64,
            path as u64,
            u64::from(mode),
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn renameat(
    olddirfd: c_int,
    oldpath: *const c_char,
    newdirfd: c_int,
    newpath: *const c_char,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall6(
            crate::raw::nr::RENAMEAT,
            [
                olddirfd as i64 as u64,
                oldpath as u64,
                newdirfd as i64 as u64,
                newpath as u64,
                0,
                0,
            ],
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn linkat(
    olddirfd: c_int,
    oldpath: *const c_char,
    newdirfd: c_int,
    newpath: *const c_char,
    flags: c_int,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall6(
            crate::raw::nr::LINKAT,
            [
                olddirfd as i64 as u64,
                oldpath as u64,
                newdirfd as i64 as u64,
                newpath as u64,
                flags as u64,
                0,
            ],
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn symlinkat(
    target: *const c_char,
    newdirfd: c_int,
    linkpath: *const c_char,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall3(
            crate::raw::nr::SYMLINKAT,
            target as u64,
            newdirfd as i64 as u64,
            linkpath as u64,
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn readlinkat(
    dirfd: c_int,
    path: *const c_char,
    buffer: *mut c_char,
    size: usize,
) -> crate::c_types::ssize_t {
    let r = unsafe {
        crate::raw::syscall6(
            crate::raw::nr::READLINKAT,
            [
                dirfd as i64 as u64,
                path as u64,
                buffer as u64,
                size as u64,
                0,
                0,
            ],
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        r as crate::c_types::ssize_t
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn faccessat(
    dirfd: c_int,
    path: *const c_char,
    mode: c_int,
    flags: c_int,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall6(
            crate::raw::nr::FACCESSAT,
            [
                dirfd as i64 as u64,
                path as u64,
                mode as u64,
                flags as u64,
                0,
                0,
            ],
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn symlink(target: *const c_char, linkpath: *const c_char) -> c_int {
    let r =
        unsafe { crate::raw::syscall3(crate::raw::nr::SYMLINK, target as u64, linkpath as u64, 0) };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn link(oldpath: *const c_char, newpath: *const c_char) -> c_int {
    let r =
        unsafe { crate::raw::syscall3(crate::raw::nr::LINK, oldpath as u64, newpath as u64, 0) };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn pathconf(_path: *const c_char, name: c_int) -> core::ffi::c_long {
    match name {
        0 => 1,    // _PC_LINK_MAX
        3 => 255,  // _PC_NAME_MAX
        4 => 4096, // _PC_PATH_MAX
        _ => {
            crate::errno::set_errno(crate::errno::Errno::EINVAL);
            -1
        }
    }
}

#[c_api(header = "unistd.h")]
pub extern "C" fn fpathconf(_fd: c_int, name: c_int) -> core::ffi::c_long {
    unsafe { pathconf(ptr::null(), name) }
}

#[c_api(header = "utime.h", name = "utimbuf")]
#[repr(C)]
pub struct Utimbuf {
    pub actime: crate::c_types::time_t,
    pub modtime: crate::c_types::time_t,
}

#[c_api(header = "utime.h")]
pub unsafe extern "C" fn utime(path: *const c_char, times: *const Utimbuf) -> c_int {
    if times.is_null() {
        return unsafe { utimensat(-100, path, ptr::null(), 0) };
    }
    let input = unsafe { &*times };
    let pair = [
        crate::c_types::Timespec {
            tv_sec: input.actime,
            tv_nsec: 0,
        },
        crate::c_types::Timespec {
            tv_sec: input.modtime,
            tv_nsec: 0,
        },
    ];
    unsafe { utimensat(-100, path, pair.as_ptr(), 0) }
}

#[c_api(header = "sys/vfs.h", name = "statfs")]
#[repr(C)]
pub struct Statfs {
    pub f_type: core::ffi::c_long,
    pub f_bsize: core::ffi::c_long,
    pub f_blocks: u64,
    pub f_bfree: u64,
    pub f_bavail: u64,
    pub f_files: u64,
    pub f_ffree: u64,
    pub f_fsid: [c_int; 2],
    pub f_namelen: core::ffi::c_long,
    pub f_frsize: core::ffi::c_long,
    pub f_flags: core::ffi::c_long,
    pub f_spare: [core::ffi::c_long; 4],
}

#[c_api(header = "sys/vfs.h")]
pub unsafe extern "C" fn statfs(path: *const c_char, buf: *mut Statfs) -> c_int {
    let r = unsafe { crate::raw::syscall3(crate::raw::nr::STATFS, path as u64, buf as u64, 0) };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "sys/vfs.h")]
pub unsafe extern "C" fn fstatfs(fd: c_int, buf: *mut Statfs) -> c_int {
    let r =
        unsafe { crate::raw::syscall3(crate::raw::nr::FSTATFS, fd as i64 as u64, buf as u64, 0) };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "sys/statvfs.h")]
pub unsafe extern "C" fn statvfs(path: *const c_char, buf: *mut c_void) -> c_int {
    if buf.is_null() {
        crate::errno::set_errno(crate::errno::Errno::EFAULT);
        return -1;
    }
    let mut kstat = [0u64; 15]; // 120-byte Linux struct statfs
    let r = unsafe {
        crate::raw::syscall3(
            crate::raw::nr::STATFS,
            path as u64,
            kstat.as_mut_ptr() as u64,
            0,
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        return -1;
    }
    // Map Linux statfs fields into POSIX struct statvfs (unsigned long fields).
    let out = buf.cast::<u64>();
    unsafe {
        out.add(0).write(kstat[1]); // f_bsize
        out.add(1).write(kstat[9]); // f_frsize
        out.add(2).write(kstat[2]); // f_blocks
        out.add(3).write(kstat[3]); // f_bfree
        out.add(4).write(kstat[4]); // f_bavail
        out.add(5).write(kstat[5]); // f_files
        out.add(6).write(kstat[6]); // f_ffree
        out.add(7).write(kstat[6]); // f_favail
        out.add(8).write(0); // f_fsid
        out.add(9).write(0); // f_flag
        out.add(10).write(kstat[8]); // f_namemax
    }
    0
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn truncate(path: *const c_char, length: crate::c_types::off_t) -> c_int {
    let fd = unsafe { crate::c::open(path, crate::c_types::O_WRONLY) };
    if fd < 0 {
        return -1;
    }
    let result = crate::c_fs::ftruncate(fd, length);
    crate::c::close(fd);
    result
}

#[c_api(header = "sys/time.h")]
pub unsafe extern "C" fn utimes(path: *const c_char, times: *const crate::c_fs::Timeval) -> c_int {
    let r = unsafe { crate::raw::syscall3(crate::raw::nr::UTIMES, path as u64, times as u64, 0) };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "sys/stat.h")]
pub unsafe extern "C" fn utimensat(
    dirfd: c_int,
    path: *const c_char,
    times: *const crate::c_types::Timespec,
    flags: c_int,
) -> c_int {
    let r = unsafe {
        crate::raw::syscall6(
            crate::raw::nr::UTIMENSAT,
            [
                dirfd as i64 as u64,
                path as u64,
                times as u64,
                flags as u64,
                0,
                0,
            ],
        )
    };
    if r < 0 {
        crate::errno::set_errno(crate::errno::Errno((-r) as i32));
        -1
    } else {
        0
    }
}

#[c_api(header = "sys/stat.h")]
pub unsafe extern "C" fn futimens(fd: c_int, times: *const crate::c_types::Timespec) -> c_int {
    unsafe { utimensat(fd, ptr::null(), times, 0) }
}

#[c_api(header = "dirent.h")]
pub extern "C" fn fdopendir(fd: c_int) -> *mut crate::c_fs::Directory {
    crate::c_fs::directory_from_fd(fd)
}

#[c_api(header = "unistd.h")]
pub extern "C" fn alarm(_seconds: core::ffi::c_uint) -> core::ffi::c_uint {
    0
}

#[c_api(header = "sys/resource.h")]
pub unsafe extern "C" fn getrlimit(resource: c_int, rlim: *mut c_void) -> c_int {
    if rlim.is_null() {
        crate::errno::set_errno(crate::errno::Errno::EFAULT);
        return -1;
    }
    let out = rlim.cast::<u64>();
    match resource {
        3 => {
            // RLIMIT_STACK: 8 MiB default user stack
            unsafe {
                out.write(8 * 1024 * 1024);
                out.add(1).write(u64::MAX);
            }
            0
        }
        7 => {
            let limit = crate::c_process::getdtablesize() as u64;
            unsafe {
                out.write(limit);
                out.add(1).write(limit);
            }
            0
        }
        _ => {
            crate::errno::set_errno(crate::errno::Errno::EINVAL);
            -1
        }
    }
}

#[c_api(header = "sys/resource.h")]
pub unsafe extern "C" fn setrlimit(_resource: c_int, _rlim: *const c_void) -> c_int {
    0
}

#[c_api(header = "sys/resource.h")]
pub unsafe extern "C" fn getrusage(who: c_int, usage: *mut crate::c_types::Rusage) -> c_int {
    if usage.is_null() {
        crate::errno::set_errno(crate::errno::Errno::EFAULT);
        return -1;
    }
    if who != 0 && who != -1 {
        crate::errno::set_errno(crate::errno::Errno::EINVAL);
        return -1;
    }
    unsafe {
        core::ptr::write_bytes(usage, 0, 1);
    }
    0
}

#[c_api(header = "langinfo.h")]
pub extern "C" fn nl_langinfo(item: c_int) -> *mut c_char {
    let s: &[u8] = match item {
        14 if crate::c_std::utf8_locale() => b"UTF-8\0",
        14 => b"ASCII\0",
        0x20028 => b"%a %b %e %H:%M:%S %Y\0",
        0x20029 => b"%m/%d/%y\0",
        0x2002a => b"%H:%M:%S\0",
        0x2002b => b"%I:%M:%S %p\0",
        0x20026 => b"AM\0",
        0x20027 => b"PM\0",
        0x10000 => b".\0",
        0x50000 => b"^[yY]\0",
        0x50001 => b"^[nN]\0",
        _ => b"\0",
    };
    s.as_ptr().cast_mut().cast::<c_char>()
}
