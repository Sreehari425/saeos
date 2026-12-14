//! Canonical C ABI typedefs, constants, and shared structs for the SaeOS C SDK.
//!
//! `mkheaders` generates the corresponding C definitions directly from the
//! `#[c_api(...)]` items in this module during `make headers_install`.

#![allow(non_camel_case_types)]

use core::ffi::{c_int, c_long, c_uint, c_ulong};
use saeos_c_api_macros::c_api;

// ---- <sys/types.h> ----

#[c_api(header = "sys/types.h")]
pub type ssize_t = c_long;
#[c_api(header = "sys/types.h")]
pub type off_t = c_long;
#[c_api(header = "sys/types.h")]
pub type time_t = c_long;
#[c_api(header = "sys/types.h")]
pub type pid_t = c_int;
#[c_api(header = "sys/types.h")]
pub type mode_t = c_uint;
#[c_api(header = "sys/types.h")]
pub type uid_t = c_uint;
#[c_api(header = "sys/types.h")]
pub type gid_t = c_uint;
#[c_api(header = "sys/types.h")]
pub type dev_t = c_ulong;
#[c_api(header = "sys/types.h")]
pub type ino_t = c_ulong;
#[c_api(header = "sys/types.h")]
pub type nlink_t = c_ulong;
#[c_api(header = "sys/types.h")]
pub type blksize_t = c_long;
#[c_api(header = "sys/types.h")]
pub type blkcnt_t = c_long;

// Provided by Clang's <stdint.h> on x86_64 LP64; mirrored here for Rust signatures.
pub type intmax_t = c_long;
pub type uintmax_t = c_ulong;

// ---- <sys/time.h> ----

#[c_api(header = "sys/time.h")]
pub type suseconds_t = c_long;

// ---- <time.h> ----

#[c_api(header = "time.h")]
pub type clockid_t = c_int;

#[c_api(header = "time.h")]
pub const CLOCK_REALTIME: clockid_t = 0;
#[c_api(header = "time.h")]
pub const CLOCK_MONOTONIC: clockid_t = 1;
#[c_api(header = "time.h")]
pub const CLOCK_PROCESS_CPUTIME_ID: clockid_t = 2;
#[c_api(header = "time.h")]
pub const CLOCK_REALTIME_COARSE: clockid_t = 5;
#[c_api(header = "time.h")]
pub const CLOCK_MONOTONIC_COARSE: clockid_t = 6;
#[c_api(header = "time.h")]
pub const CLOCK_BOOTTIME: clockid_t = 7;
#[c_api(header = "time.h")]
pub type clock_t = c_long;
#[c_api(header = "time.h")]
pub const CLOCKS_PER_SEC: clock_t = 1_000_000;

#[c_api(header = "time.h", name = "timespec")]
#[repr(C)]
pub struct Timespec {
    pub tv_sec: time_t,
    pub tv_nsec: c_long,
}

// ---- <sys/stat.h> ----

#[c_api(header = "sys/stat.h", name = "stat")]
#[repr(C)]
pub struct Stat {
    pub st_dev: dev_t,
    pub st_ino: ino_t,
    pub st_nlink: nlink_t,
    pub st_mode: mode_t,
    pub st_uid: uid_t,
    pub st_gid: gid_t,
    pub __pad: c_uint,
    pub st_rdev: dev_t,
    pub st_size: off_t,
    pub st_blksize: blksize_t,
    pub st_blocks: blkcnt_t,
    pub st_atim: Timespec,
    pub st_mtim: Timespec,
    pub st_ctim: Timespec,
    pub __reserved: [c_long; 3],
}

const _: () = {
    assert!(core::mem::size_of::<Stat>() == 144);
    assert!(core::mem::offset_of!(Stat, st_mtim) == 88);
};

#[c_api(header = "sys/stat.h")]
pub const S_IFMT: mode_t = 0o170000;
#[c_api(header = "sys/stat.h")]
pub const S_IFIFO: mode_t = 0o010000;
#[c_api(header = "sys/stat.h")]
pub const S_IFCHR: mode_t = 0o020000;
#[c_api(header = "sys/stat.h")]
pub const S_IFDIR: mode_t = 0o040000;
#[c_api(header = "sys/stat.h")]
pub const S_IFBLK: mode_t = 0o060000;
#[c_api(header = "sys/stat.h")]
pub const S_IFREG: mode_t = 0o100000;
#[c_api(header = "sys/stat.h")]
pub const S_IFLNK: mode_t = 0o120000;
#[c_api(header = "sys/stat.h")]
pub const S_IFSOCK: mode_t = 0o140000;
#[c_api(header = "sys/stat.h")]
pub const S_IRUSR: mode_t = 0o0400;
#[c_api(header = "sys/stat.h")]
pub const S_IWUSR: mode_t = 0o0200;
#[c_api(header = "sys/stat.h")]
pub const S_IXUSR: mode_t = 0o0100;
#[c_api(header = "sys/stat.h")]
pub const S_IRWXU: mode_t = 0o0700;
#[c_api(header = "sys/stat.h")]
pub const S_IRGRP: mode_t = 0o0040;
#[c_api(header = "sys/stat.h")]
pub const S_IWGRP: mode_t = 0o0020;
#[c_api(header = "sys/stat.h")]
pub const S_IXGRP: mode_t = 0o0010;
#[c_api(header = "sys/stat.h")]
pub const S_IRWXG: mode_t = 0o0070;
#[c_api(header = "sys/stat.h")]
pub const S_IROTH: mode_t = 0o0004;
#[c_api(header = "sys/stat.h")]
pub const S_IWOTH: mode_t = 0o0002;
#[c_api(header = "sys/stat.h")]
pub const S_IXOTH: mode_t = 0o0001;
#[c_api(header = "sys/stat.h")]
pub const S_IRWXO: mode_t = 0o0007;
#[c_api(header = "sys/stat.h")]
pub const S_ISUID: mode_t = 0o4000;
#[c_api(header = "sys/stat.h")]
pub const S_ISGID: mode_t = 0o2000;
#[c_api(header = "sys/stat.h")]
pub const S_ISVTX: mode_t = 0o1000;

// ---- <unistd.h> ----

#[c_api(header = "unistd.h")]
pub const STDIN_FILENO: c_int = 0;
#[c_api(header = "unistd.h")]
pub const STDOUT_FILENO: c_int = 1;
#[c_api(header = "unistd.h")]
pub const STDERR_FILENO: c_int = 2;
#[c_api(header = "unistd.h")]
pub const SEEK_SET: c_int = 0;
#[c_api(header = "unistd.h")]
pub const SEEK_CUR: c_int = 1;
#[c_api(header = "unistd.h")]
pub const SEEK_END: c_int = 2;
#[c_api(header = "unistd.h")]
pub const F_OK: c_int = 0;
#[c_api(header = "unistd.h")]
pub const X_OK: c_int = 1;
#[c_api(header = "unistd.h")]
pub const W_OK: c_int = 2;
#[c_api(header = "unistd.h")]
pub const R_OK: c_int = 4;

// ---- <fcntl.h> ----

#[c_api(header = "fcntl.h")]
pub const O_ACCMODE: c_int = 0o00000003;
#[c_api(header = "fcntl.h")]
pub const O_RDONLY: c_int = 0o00000000;
#[c_api(header = "fcntl.h")]
pub const O_WRONLY: c_int = 0o00000001;
#[c_api(header = "fcntl.h")]
pub const O_RDWR: c_int = 0o00000002;
#[c_api(header = "fcntl.h")]
pub const O_CREAT: c_int = 0o00000100;
#[c_api(header = "fcntl.h")]
pub const O_EXCL: c_int = 0o00000200;
#[c_api(header = "fcntl.h")]
pub const O_TRUNC: c_int = 0o00001000;
#[c_api(header = "fcntl.h")]
pub const O_APPEND: c_int = 0o00002000;
#[c_api(header = "fcntl.h")]
pub const O_NONBLOCK: c_int = 0o00004000;
#[c_api(header = "fcntl.h")]
pub const O_DIRECTORY: c_int = 0o00200000;
#[c_api(header = "fcntl.h")]
pub const O_CLOEXEC: c_int = 0o02000000;
#[c_api(header = "fcntl.h")]
pub const F_DUPFD: c_int = 0;
#[c_api(header = "fcntl.h")]
pub const F_GETFD: c_int = 1;
#[c_api(header = "fcntl.h")]
pub const F_SETFD: c_int = 2;
#[c_api(header = "fcntl.h")]
pub const F_GETFL: c_int = 3;
#[c_api(header = "fcntl.h")]
pub const F_SETFL: c_int = 4;
#[c_api(header = "fcntl.h")]
pub const FD_CLOEXEC: c_int = 1;

// ---- <dirent.h> ----

#[c_api(header = "dirent.h")]
pub const DT_UNKNOWN: u8 = 0;
#[c_api(header = "dirent.h")]
pub const DT_FIFO: u8 = 1;
#[c_api(header = "dirent.h")]
pub const DT_CHR: u8 = 2;
#[c_api(header = "dirent.h")]
pub const DT_DIR: u8 = 4;
#[c_api(header = "dirent.h")]
pub const DT_BLK: u8 = 6;
#[c_api(header = "dirent.h")]
pub const DT_REG: u8 = 8;
#[c_api(header = "dirent.h")]
pub const DT_LNK: u8 = 10;
#[c_api(header = "dirent.h")]
pub const DT_SOCK: u8 = 12;

// ---- <sys/wait.h> ----

#[c_api(header = "sys/wait.h")]
pub const WNOHANG: c_int = 1;

// ---- <signal.h> ----

#[c_api(header = "signal.h")]
pub type sig_atomic_t = c_int;
#[c_api(header = "signal.h")]
pub type sigset_t = c_ulong;

/// Function-pointer-sized signal disposition (`SIG_DFL`, `SIG_IGN`, `SIG_ERR`,
/// or a handler address). Kept as `usize` in Rust because sentinel values
/// `0`, `1`, and `-1` are not valid Rust function pointers.
#[c_api(
    header = "signal.h",
    name = "__saeos_sighandler_t",
    c_typedef = "void (*__saeos_sighandler_t)(int)"
)]
pub type SigHandler = usize;

#[c_api(header = "signal.h")]
pub const SIGHUP: c_int = 1;
#[c_api(header = "signal.h")]
pub const SIGINT: c_int = 2;
#[c_api(header = "signal.h")]
pub const SIGQUIT: c_int = 3;
#[c_api(header = "signal.h")]
pub const SIGILL: c_int = 4;
#[c_api(header = "signal.h")]
pub const SIGTRAP: c_int = 5;
#[c_api(header = "signal.h")]
pub const SIGBUS: c_int = 7;
#[c_api(header = "signal.h")]
pub const SIGABRT: c_int = 6;
#[c_api(header = "signal.h")]
pub const SIGFPE: c_int = 8;
#[c_api(header = "signal.h")]
pub const SIGKILL: c_int = 9;
#[c_api(header = "signal.h")]
pub const SIGUSR1: c_int = 10;
#[c_api(header = "signal.h")]
pub const SIGSEGV: c_int = 11;
#[c_api(header = "signal.h")]
pub const SIGPIPE: c_int = 13;
#[c_api(header = "signal.h")]
pub const SIGALRM: c_int = 14;
#[c_api(header = "signal.h")]
pub const SIGTERM: c_int = 15;
#[c_api(header = "signal.h")]
pub const SIGCHLD: c_int = 17;
#[c_api(header = "signal.h")]
pub const SIGCONT: c_int = 18;
#[c_api(header = "signal.h")]
pub const SIGSTOP: c_int = 19;
#[c_api(header = "signal.h")]
pub const SIGTSTP: c_int = 20;
#[c_api(header = "signal.h")]
pub const SIGTTIN: c_int = 21;
#[c_api(header = "signal.h")]
pub const SIGTTOU: c_int = 22;
#[c_api(header = "signal.h")]
pub const SIGWINCH: c_int = 28;
#[c_api(header = "signal.h")]
pub const SIGUSR2: c_int = 12;
#[c_api(header = "signal.h")]
pub const SA_NOCLDSTOP: c_int = 1;
#[c_api(header = "signal.h")]
pub const SA_SIGINFO: c_int = 4;
#[c_api(header = "signal.h")]
pub const SA_ONSTACK: c_int = 0x0800_0000;
#[c_api(header = "signal.h")]
pub const SA_RESETHAND: c_int = 0x8000_0000_u32 as c_int;
#[c_api(header = "signal.h")]
pub const SA_NODEFER: c_int = 0x4000_0000;
#[c_api(header = "signal.h")]
pub const SA_RESTART: c_int = 0x10000000;
#[c_api(header = "signal.h")]
pub const SIG_BLOCK: c_int = 0;
#[c_api(header = "signal.h")]
pub const SIG_UNBLOCK: c_int = 1;
#[c_api(header = "signal.h")]
pub const SIG_SETMASK: c_int = 2;

// ---- <sys/select.h> ----

#[c_api(header = "sys/select.h")]
pub const FD_SETSIZE: c_int = 1024;

#[c_api(header = "sys/select.h", name = "fd_set", typedef)]
#[repr(C)]
pub struct FdSet {
    pub __words: [c_ulong; 16],
}

// ---- <stdio.h> ----

#[c_api(header = "stdio.h")]
pub const EOF: c_int = -1;
#[c_api(header = "stdio.h")]
pub const BUFSIZ: usize = 4096;
#[c_api(header = "stdio.h")]
pub const FILENAME_MAX: usize = 4096;
#[c_api(header = "stdio.h")]
pub const _IOFBF: c_int = 0;
#[c_api(header = "stdio.h")]
pub const _IOLBF: c_int = 1;
#[c_api(header = "stdio.h")]
pub const _IONBF: c_int = 2;

// ---- <stdlib.h> ----

#[c_api(header = "stdlib.h")]
pub const EXIT_SUCCESS: c_int = 0;
#[c_api(header = "stdlib.h")]
pub const EXIT_FAILURE: c_int = 1;

// ---- <locale.h> ----

#[c_api(header = "locale.h")]
pub const LC_CTYPE: c_int = 0;
#[c_api(header = "locale.h")]
pub const LC_NUMERIC: c_int = 1;
#[c_api(header = "locale.h")]
pub const LC_TIME: c_int = 2;
#[c_api(header = "locale.h")]
pub const LC_COLLATE: c_int = 3;
#[c_api(header = "locale.h")]
pub const LC_MONETARY: c_int = 4;
#[c_api(header = "locale.h")]
pub const LC_MESSAGES: c_int = 5;
#[c_api(header = "locale.h")]
pub const LC_ALL: c_int = 6;

// ---- <sys/mman.h> ----

#[c_api(header = "sys/mman.h")]
pub const PROT_NONE: c_int = 0;
#[c_api(header = "sys/mman.h")]
pub const PROT_READ: c_int = 1;
#[c_api(header = "sys/mman.h")]
pub const PROT_WRITE: c_int = 2;
#[c_api(header = "sys/mman.h")]
pub const PROT_EXEC: c_int = 4;
#[c_api(header = "sys/mman.h")]
pub const MAP_SHARED: c_int = 1;
#[c_api(header = "sys/mman.h")]
pub const MAP_PRIVATE: c_int = 2;
#[c_api(header = "sys/mman.h")]
pub const MAP_ANONYMOUS: c_int = 0x20;
#[c_api(header = "sys/mman.h")]
pub const MAP_ANON: c_int = 0x20;

// ---- <fenv.h> ----

#[c_api(header = "fenv.h")]
pub const FE_TONEAREST: c_int = 0;
#[c_api(header = "fenv.h")]
pub const FE_DOWNWARD: c_int = 0x400;
#[c_api(header = "fenv.h")]
pub const FE_UPWARD: c_int = 0x800;
#[c_api(header = "fenv.h")]
pub const FE_TOWARDZERO: c_int = 0xc00;
#[c_api(header = "fenv.h")]
pub const FE_INVALID: c_int = 0x01;
#[c_api(header = "fenv.h")]
pub const FE_DIVBYZERO: c_int = 0x04;
#[c_api(header = "fenv.h")]
pub const FE_OVERFLOW: c_int = 0x08;
#[c_api(header = "fenv.h")]
pub const FE_UNDERFLOW: c_int = 0x10;
#[c_api(header = "fenv.h")]
pub const FE_INEXACT: c_int = 0x20;
#[c_api(header = "fenv.h")]
pub const FE_ALL_EXCEPT: c_int = 0x3d;
#[c_api(header = "fenv.h")]
pub type fexcept_t = core::ffi::c_uint;

// ---- <sys/resource.h> ----

#[cfg(feature = "c-runtime")]
#[c_api(header = "sys/resource.h", name = "rusage")]
#[repr(C)]
pub struct Rusage {
    pub ru_utime: crate::c_fs::Timeval,
    pub ru_stime: crate::c_fs::Timeval,
    pub ru_maxrss: c_long,
    pub ru_ixrss: c_long,
    pub ru_idrss: c_long,
    pub ru_isrss: c_long,
    pub ru_minflt: c_long,
    pub ru_majflt: c_long,
    pub ru_nswap: c_long,
    pub ru_inblock: c_long,
    pub ru_oublock: c_long,
    pub ru_msgsnd: c_long,
    pub ru_msgrcv: c_long,
    pub ru_nsignals: c_long,
    pub ru_nvcsw: c_long,
    pub ru_nivcsw: c_long,
}
