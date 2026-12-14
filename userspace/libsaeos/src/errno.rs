//! Error numbers (Linux's) and the per-thread `errno` the C interface sets.

use core::ffi::c_int;
use saeos_c_api_macros::c_api;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Errno(pub i32);

pub type Result<T> = core::result::Result<T, Errno>;

#[c_api(header = "errno.h")]
impl Errno {
    pub const EPERM: Self = Self(1);
    pub const ENOENT: Self = Self(2);
    pub const ESRCH: Self = Self(3);
    pub const EINTR: Self = Self(4);
    pub const EIO: Self = Self(5);
    pub const ENXIO: Self = Self(6);
    pub const ENOKEY: Self = Self(126);
    pub const EBADMSG: Self = Self(74);
    pub const E2BIG: Self = Self(7);
    pub const ENOEXEC: Self = Self(8);
    pub const EBADF: Self = Self(9);
    pub const ECHILD: Self = Self(10);
    pub const EAGAIN: Self = Self(11);
    pub const ENOMEM: Self = Self(12);
    pub const EACCES: Self = Self(13);
    pub const EFAULT: Self = Self(14);
    pub const EBUSY: Self = Self(16);
    pub const EEXIST: Self = Self(17);
    pub const EXDEV: Self = Self(18);
    pub const ENODEV: Self = Self(19);
    pub const ENOTDIR: Self = Self(20);
    pub const EISDIR: Self = Self(21);
    pub const EINVAL: Self = Self(22);
    pub const ENFILE: Self = Self(23);
    pub const EMFILE: Self = Self(24);
    pub const ENOTTY: Self = Self(25);
    pub const ETXTBSY: Self = Self(26);
    pub const ENOSPC: Self = Self(28);
    pub const ESPIPE: Self = Self(29);
    pub const EROFS: Self = Self(30);
    pub const EDEADLK: Self = Self(35);
    pub const EMLINK: Self = Self(31);
    pub const EPIPE: Self = Self(32);
    pub const ERANGE: Self = Self(34);
    pub const ENAMETOOLONG: Self = Self(36);
    pub const ENOSYS: Self = Self(38);
    pub const ENOTEMPTY: Self = Self(39);
    pub const ELOOP: Self = Self(40);
    pub const ENOMSG: Self = Self(42);
    pub const EOVERFLOW: Self = Self(75);
    pub const EILSEQ: Self = Self(84);
    pub const ENOTSOCK: Self = Self(88);
    pub const EMSGSIZE: Self = Self(90);
    pub const EPROTONOSUPPORT: Self = Self(93);
    pub const EOPNOTSUPP: Self = Self(95);
    pub const ENOTSUP: Self = Self::EOPNOTSUPP;
    pub const EAFNOSUPPORT: Self = Self(97);
    pub const EADDRINUSE: Self = Self(98);
    pub const EADDRNOTAVAIL: Self = Self(99);
    pub const ENETUNREACH: Self = Self(101);
    pub const ECONNRESET: Self = Self(104);
    pub const ENOBUFS: Self = Self(105);
    pub const EISCONN: Self = Self(106);
    pub const ENOTCONN: Self = Self(107);
    pub const ETIMEDOUT: Self = Self(110);
    pub const ECONNREFUSED: Self = Self(111);
    pub const EALREADY: Self = Self(114);
    pub const EINPROGRESS: Self = Self(115);
    pub const EDQUOT: Self = Self(122);

    pub const fn name(self) -> &'static str {
        match self.0 {
            1 => "EPERM",
            2 => "ENOENT",
            3 => "ESRCH",
            4 => "EINTR",
            5 => "EIO",
            6 => "ENXIO",
            126 => "ENOKEY",
            74 => "EBADMSG",
            7 => "E2BIG",
            8 => "ENOEXEC",
            9 => "EBADF",
            10 => "ECHILD",
            11 => "EAGAIN",
            12 => "ENOMEM",
            13 => "EACCES",
            14 => "EFAULT",
            16 => "EBUSY",
            17 => "EEXIST",
            18 => "EXDEV",
            19 => "ENODEV",
            20 => "ENOTDIR",
            21 => "EISDIR",
            22 => "EINVAL",
            24 => "EMFILE",
            25 => "ENOTTY",
            28 => "ENOSPC",
            29 => "ESPIPE",
            32 => "Broken pipe",
            34 => "ERANGE",
            36 => "ENAMETOOLONG",
            38 => "ENOSYS",
            39 => "ENOTEMPTY",
            40 => "ELOOP",
            42 => "ENOMSG",
            75 => "EOVERFLOW",
            84 => "EILSEQ",
            88 => "ENOTSOCK",
            90 => "EMSGSIZE",
            93 => "EPROTONOSUPPORT",
            95 => "EOPNOTSUPP",
            97 => "EAFNOSUPPORT",
            98 => "EADDRINUSE",
            99 => "EADDRNOTAVAIL",
            101 => "ENETUNREACH",
            104 => "Connection reset by peer",
            105 => "ENOBUFS",
            106 => "Socket is connected",
            107 => "Socket is not connected",
            110 => "Connection timed out",
            111 => "Connection refused",
            114 => "Operation already in progress",
            115 => "Operation in progress",
            _ => "E?",
        }
    }

    /// A human-readable description, like `strerror`.
    pub const fn description(self) -> &'static str {
        match self.0 {
            1 => "Operation not permitted",
            2 => "No such file or directory",
            3 => "No such process",
            4 => "Interrupted system call",
            5 => "Input/output error",
            7 => "Argument list too long",
            8 => "Exec format error",
            9 => "Bad file descriptor",
            10 => "No child processes",
            11 => "Resource temporarily unavailable",
            12 => "Cannot allocate memory",
            13 => "Permission denied",
            14 => "Bad address",
            16 => "Device or resource busy",
            17 => "File exists",
            19 => "No such device",
            20 => "Not a directory",
            21 => "Is a directory",
            22 => "Invalid argument",
            24 => "Too many open files",
            25 => "Inappropriate ioctl for device",
            28 => "No space left on device",
            29 => "Illegal seek",
            32 => "Broken pipe",
            34 => "Numerical result out of range",
            36 => "File name too long",
            38 => "Function not implemented",
            39 => "Directory not empty",
            75 => "Value too large for defined data type",
            88 => "Socket operation on non-socket",
            90 => "Message too long",
            93 => "Protocol not supported",
            95 => "Operation not supported",
            97 => "Address family not supported",
            98 => "Address already in use",
            99 => "Cannot assign requested address",
            101 => "Network is unreachable",
            104 => "Connection reset by peer",
            105 => "No buffer space available",
            106 => "Socket is connected",
            107 => "Socket is not connected",
            110 => "Connection timed out",
            111 => "Connection refused",
            114 => "Operation already in progress",
            115 => "Operation in progress",
            _ => "Unknown error",
        }
    }
}

impl core::fmt::Display for Errno {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(self.description())
    }
}

/// A raw syscall result: `-4095..=-1` is an error, as in Linux's ABI.
pub fn check(result: i64) -> Result<u64> {
    if (-4095..0).contains(&result) {
        Err(Errno(-result as i32))
    } else {
        Ok(result as u64)
    }
}

/// The C `errno`: one per thread, in thread-local storage.
#[thread_local]
static mut ERRNO: c_int = 0;

/// Where `errno` lives (C's `errno` macro expands to `*__errno_location()`).
#[c_api(header = "errno.h")]
pub extern "C" fn __errno_location() -> *mut c_int {
    &raw mut ERRNO
}

pub fn set_errno(error: Errno) {
    unsafe { *__errno_location() = error.0 };
}

pub fn errno() -> Errno {
    Errno(unsafe { *__errno_location() })
}
