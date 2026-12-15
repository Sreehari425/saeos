//! Linux-compatible event, IPC, and shared-memory C API (`SAEOS_1.11`).

#![allow(non_camel_case_types, dead_code, clippy::missing_safety_doc)]

use crate::{
    c::c_result,
    c_stdio::{File, fgetc},
    c_types::{Timespec, clockid_t, mode_t, sigset_t},
    errno::{Errno, set_errno},
    raw::{self, nr},
};
use core::ffi::{c_char, c_int, c_uint, c_void};
use saeos_c_api_macros::c_api;

#[repr(C)]
pub struct EpollEvent {
    pub _opaque: [u8; 12],
}

#[repr(C)]
pub struct Itimerspec {
    pub it_interval: Timespec,
    pub it_value: Timespec,
}

#[repr(C)]
pub struct Msghdr {
    pub _opaque: [u8; 56],
}

#[repr(C)]
pub struct Iovec {
    pub iov_base: *mut c_void,
    pub iov_len: usize,
}

pub type eventfd_t = u64;

// --- epoll ---

#[c_api(header = "sys/epoll.h")]
pub extern "C" fn epoll_create(size: c_int) -> c_int {
    if size <= 0 {
        set_errno(Errno::EINVAL);
        return -1;
    }
    epoll_create1(0)
}

#[c_api(header = "sys/epoll.h")]
pub extern "C" fn epoll_create1(flags: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::EPOLL_CREATE1, flags as u64, 0, 0) }) as c_int
}

#[c_api(header = "sys/epoll.h")]
pub unsafe extern "C" fn epoll_ctl(
    epfd: c_int,
    op: c_int,
    fd: c_int,
    event: *mut EpollEvent,
) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            nr::EPOLL_CTL,
            [epfd as u64, op as u64, fd as u64, event as u64, 0, 0],
        )
    }) as c_int
}

#[c_api(header = "sys/epoll.h")]
pub unsafe extern "C" fn epoll_wait(
    epfd: c_int,
    events: *mut EpollEvent,
    maxevents: c_int,
    timeout: c_int,
) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            nr::EPOLL_WAIT,
            [
                epfd as u64,
                events as u64,
                maxevents as u64,
                timeout as u64,
                0,
                0,
            ],
        )
    }) as c_int
}

#[c_api(header = "sys/epoll.h")]
pub unsafe extern "C" fn epoll_pwait(
    epfd: c_int,
    events: *mut EpollEvent,
    maxevents: c_int,
    timeout: c_int,
    sigmask: *const sigset_t,
) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            nr::EPOLL_PWAIT,
            [
                epfd as u64,
                events as u64,
                maxevents as u64,
                timeout as u64,
                sigmask as u64,
                8,
            ],
        )
    }) as c_int
}

// --- timerfd ---

#[c_api(header = "sys/timerfd.h")]
pub extern "C" fn timerfd_create(clockid: c_int, flags: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::TIMERFD_CREATE, clockid as u64, flags as u64, 0) }) as c_int
}

#[c_api(header = "sys/timerfd.h")]
pub unsafe extern "C" fn timerfd_settime(
    fd: c_int,
    flags: c_int,
    new_value: *const Itimerspec,
    old_value: *mut Itimerspec,
) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            nr::TIMERFD_SETTIME,
            [
                fd as u64,
                flags as u64,
                new_value as u64,
                old_value as u64,
                0,
                0,
            ],
        )
    }) as c_int
}

#[c_api(header = "sys/timerfd.h")]
pub unsafe extern "C" fn timerfd_gettime(fd: c_int, curr_value: *mut Itimerspec) -> c_int {
    c_result(unsafe { raw::syscall3(nr::TIMERFD_GETTIME, fd as u64, curr_value as u64, 0) })
        as c_int
}

// --- eventfd ---

#[c_api(header = "sys/eventfd.h")]
pub extern "C" fn eventfd(initval: c_uint, flags: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::EVENTFD2, initval as u64, flags as u64, 0) }) as c_int
}

#[c_api(header = "sys/eventfd.h")]
pub unsafe extern "C" fn eventfd_read(fd: c_int, value: *mut eventfd_t) -> c_int {
    if value.is_null() {
        set_errno(Errno::EFAULT);
        return -1;
    }
    let n = unsafe { raw::syscall3(nr::READ, fd as u64, value as u64, 8) };
    if n == 8 {
        0
    } else if n < 0 {
        c_result(n) as c_int
    } else {
        set_errno(Errno::EINVAL);
        -1
    }
}

#[c_api(header = "sys/eventfd.h")]
pub extern "C" fn eventfd_write(fd: c_int, value: eventfd_t) -> c_int {
    let bytes = value.to_le_bytes();
    let n = unsafe { raw::syscall3(nr::WRITE, fd as u64, bytes.as_ptr() as u64, 8) };
    if n == 8 {
        0
    } else if n < 0 {
        c_result(n) as c_int
    } else {
        set_errno(Errno::EINVAL);
        -1
    }
}

// --- signalfd ---

#[c_api(header = "sys/signalfd.h")]
pub unsafe extern "C" fn signalfd(fd: c_int, mask: *const sigset_t, flags: c_int) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            nr::SIGNALFD4,
            [fd as u64, mask as u64, 8, flags as u64, 0, 0],
        )
    }) as c_int
}

// --- memfd & POSIX shm ---

#[c_api(header = "sys/mman.h")]
pub unsafe extern "C" fn memfd_create(name: *const c_char, flags: c_uint) -> c_int {
    c_result(unsafe { raw::syscall3(nr::MEMFD_CREATE, name as u64, flags as u64, 0) }) as c_int
}

fn shm_path(name: *const c_char, out: &mut [u8; 256]) -> Result<*const c_char, Errno> {
    if name.is_null() {
        return Err(Errno::EINVAL);
    }
    let mut ptr = name;
    while unsafe { *ptr } == b'/' as c_char {
        ptr = unsafe { ptr.add(1) };
    }
    let mut len = 0usize;
    while unsafe { *ptr.add(len) } != 0 {
        if unsafe { *ptr.add(len) } == b'/' as c_char || len >= 240 {
            return Err(Errno::EINVAL);
        }
        len += 1;
    }
    if len == 0 {
        return Err(Errno::EINVAL);
    }
    let prefix = b"/tmp/.shm_";
    out[..prefix.len()].copy_from_slice(prefix);
    for i in 0..len {
        out[prefix.len() + i] = unsafe { *ptr.add(i) } as u8;
    }
    out[prefix.len() + len] = 0;
    Ok(out.as_ptr().cast())
}

#[c_api(header = "sys/mman.h")]
pub unsafe extern "C" fn shm_open(name: *const c_char, oflag: c_int, mode: mode_t) -> c_int {
    let mut buf = [0u8; 256];
    let path = match shm_path(name, &mut buf) {
        Ok(p) => p,
        Err(e) => {
            set_errno(e);
            return -1;
        }
    };
    // O_CREAT | O_EXCL (0o100 | 0o200): allocate a kernel memfd so MAP_SHARED
    // read/write works even on ramfs (used by wlroots's SHM allocator).
    const O_CREAT: c_int = 0o100;
    const O_EXCL: c_int = 0o200;
    if (oflag & (O_CREAT | O_EXCL)) == (O_CREAT | O_EXCL) {
        return unsafe { memfd_create(name, 1) }; // MFD_CLOEXEC
    }
    let flags = (oflag as u64) | 0o2000000; // O_CLOEXEC
    c_result(unsafe { raw::syscall3(nr::OPEN, path as u64, flags, mode as u64) }) as c_int
}

#[c_api(header = "sys/mman.h")]
pub unsafe extern "C" fn shm_unlink(name: *const c_char) -> c_int {
    let mut buf = [0u8; 256];
    let path = match shm_path(name, &mut buf) {
        Ok(p) => p,
        Err(e) => {
            set_errno(e);
            return -1;
        }
    };
    let ret = unsafe { raw::syscall3(nr::UNLINK, path as u64, 0, 0) };
    if ret == -(Errno::ENOENT.0 as i64) {
        return 0;
    }
    c_result(ret) as c_int
}

// --- UNIX socket IPC & scatter-gather I/O ---

#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn socketpair(
    domain: c_int,
    kind: c_int,
    protocol: c_int,
    sv: *mut c_int,
) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            nr::SOCKETPAIR,
            [domain as u64, kind as u64, protocol as u64, sv as u64, 0, 0],
        )
    }) as c_int
}

#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn sendmsg(fd: c_int, msg: *const Msghdr, flags: c_int) -> isize {
    c_result(unsafe { raw::syscall3(nr::SENDMSG, fd as u64, msg as u64, flags as u64) }) as isize
}

#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn recvmsg(fd: c_int, msg: *mut Msghdr, flags: c_int) -> isize {
    c_result(unsafe { raw::syscall3(nr::RECVMSG, fd as u64, msg as u64, flags as u64) }) as isize
}

#[c_api(header = "sys/uio.h")]
pub unsafe extern "C" fn readv(fd: c_int, iov: *const Iovec, iovcnt: c_int) -> isize {
    c_result(unsafe { raw::syscall3(nr::READV, fd as u64, iov as u64, iovcnt as u64) }) as isize
}

#[c_api(header = "sys/uio.h")]
pub unsafe extern "C" fn writev(fd: c_int, iov: *const Iovec, iovcnt: c_int) -> isize {
    c_result(unsafe { raw::syscall3(nr::WRITEV, fd as u64, iov as u64, iovcnt as u64) }) as isize
}

// --- flock, clock_getres, mkostemp ---

#[c_api(header = "sys/file.h")]
pub extern "C" fn flock(fd: c_int, operation: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::FLOCK, fd as u64, operation as u64, 0) }) as c_int
}

#[c_api(header = "time.h")]
pub unsafe extern "C" fn clock_getres(clock: clockid_t, res: *mut Timespec) -> c_int {
    c_result(unsafe { raw::syscall3(nr::CLOCK_GETRES, clock as u64, res as u64, 0) }) as c_int
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn mkostemp(template: *mut c_char, flags: c_int) -> c_int {
    let fd = unsafe { crate::c_std::mkstemp(template) };
    if fd < 0 {
        return -1;
    }
    if (flags as u64) & 0o2000000 != 0 {
        // O_CLOEXEC -> F_SETFD(FD_CLOEXEC)
        let _ = unsafe { raw::syscall3(nr::FCNTL, fd as u64, 2, 1) };
    }
    fd
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn getdelim(
    lineptr: *mut *mut c_char,
    n: *mut usize,
    delim: c_int,
    stream: *mut File,
) -> isize {
    if lineptr.is_null() || n.is_null() || stream.is_null() {
        set_errno(Errno::EINVAL);
        return -1;
    }
    let mut cap = unsafe { *n };
    let mut buf = unsafe { *lineptr };
    if buf.is_null() || cap == 0 {
        cap = 128;
        buf = crate::c::malloc(cap).cast();
        if buf.is_null() {
            set_errno(Errno::ENOMEM);
            return -1;
        }
        unsafe {
            *lineptr = buf;
            *n = cap;
        }
    }
    let mut len = 0usize;
    loop {
        let ch = unsafe { fgetc(stream) };
        if ch < 0 {
            if len == 0 {
                return -1;
            }
            break;
        }
        if len + 2 > cap {
            let new_cap = cap.saturating_mul(2);
            let new_buf: *mut c_char = unsafe { crate::c::realloc(buf.cast(), new_cap) }.cast();
            if new_buf.is_null() {
                set_errno(Errno::ENOMEM);
                return -1;
            }
            buf = new_buf;
            cap = new_cap;
            unsafe {
                *lineptr = buf;
                *n = cap;
            }
        }
        unsafe { *buf.add(len) = ch as u8 as c_char };
        len += 1;
        if ch == delim {
            break;
        }
    }
    unsafe { *buf.add(len) = 0 };
    len as isize
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn getline(
    lineptr: *mut *mut c_char,
    n: *mut usize,
    stream: *mut File,
) -> isize {
    unsafe { getdelim(lineptr, n, b'\n' as c_int, stream) }
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn mkdtemp(template: *mut c_char) -> *mut c_char {
    if template.is_null() {
        set_errno(Errno::EINVAL);
        return core::ptr::null_mut();
    }
    let mut len = 0usize;
    while unsafe { *template.add(len) } != 0 {
        len += 1;
    }
    if len < 6 {
        set_errno(Errno::EINVAL);
        return core::ptr::null_mut();
    }
    for i in (len - 6)..len {
        if unsafe { *template.add(i) } != b'X' as c_char {
            set_errno(Errno::EINVAL);
            return core::ptr::null_mut();
        }
    }
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut seed = unsafe { raw::syscall3(nr::GETPID, 0, 0, 0) as u64 }
        ^ (template as usize as u64)
        ^ 0x9e37_79b9_7f4a_7c15;
    for _ in 0..1000 {
        for i in (len - 6)..len {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let ch = ALPHABET[((seed >> 33) as usize) % ALPHABET.len()];
            unsafe { *template.add(i) = ch as c_char };
        }
        let ret = unsafe { raw::syscall3(nr::MKDIR, template as u64, 0o700, 0) };
        if ret == 0 {
            return template;
        }
        if ret != -(Errno::EEXIST.0 as i64) {
            let _ = c_result(ret);
            return core::ptr::null_mut();
        }
    }
    set_errno(Errno::EEXIST);
    core::ptr::null_mut()
}

#[c_api(header = "strings.h")]
pub extern "C" fn ffs(i: c_int) -> c_int {
    if i == 0 {
        0
    } else {
        (i.trailing_zeros() + 1) as c_int
    }
}

// A single iovec with no ancillary data or peer address.
#[repr(C)]
struct StreamMessage {
    name: usize,
    name_len: usize,
    iov: *mut Iovec,
    count: usize,
    control: usize,
    control_len: usize,
    flags: usize,
}

impl StreamMessage {
    fn new(iov: &mut Iovec) -> Self {
        Self {
            name: 0,
            name_len: 0,
            iov,
            count: 1,
            control: 0,
            control_len: 0,
            flags: 0,
        }
    }
}

#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn recv(fd: c_int, buf: *mut c_void, len: usize, flags: c_int) -> isize {
    let mut iov = Iovec {
        iov_base: buf,
        iov_len: len,
    };
    let mut msg = StreamMessage::new(&mut iov);
    unsafe { recvmsg(fd, (&raw mut msg).cast(), flags) }
}

#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn send(fd: c_int, buf: *const c_void, len: usize, flags: c_int) -> isize {
    let mut iov = Iovec {
        iov_base: buf.cast_mut(),
        iov_len: len,
    };
    let msg = StreamMessage::new(&mut iov);
    unsafe { sendmsg(fd, (&raw const msg).cast(), flags) }
}
