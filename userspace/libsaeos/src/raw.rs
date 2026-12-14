//! Raw system calls (Linux x86_64 convention): rax = number, args in rdi,
//! rsi, rdx, r10, r8, r9; the result in rax, negative errno on failure.
//! The typed layer (`fs`, `io`, `process`, ...) is built on these.

use core::arch::asm;

pub mod nr {
    pub const READ: u64 = 0;
    pub const WRITE: u64 = 1;
    pub const OPEN: u64 = 2;
    pub const CLOSE: u64 = 3;
    pub const STAT: u64 = 4;
    pub const FSTAT: u64 = 5;
    pub const LSTAT: u64 = 6;
    pub const POLL: u64 = 7;
    pub const LSEEK: u64 = 8;
    pub const MMAP: u64 = 9;
    pub const MPROTECT: u64 = 10;
    pub const MUNMAP: u64 = 11;
    pub const BRK: u64 = 12;
    pub const RT_SIGACTION: u64 = 13;
    pub const RT_SIGPROCMASK: u64 = 14;
    pub const RT_SIGRETURN: u64 = 15;
    pub const IOCTL: u64 = 16;
    pub const PREAD64: u64 = 17;
    pub const PWRITE64: u64 = 18;
    pub const READV: u64 = 19;
    pub const WRITEV: u64 = 20;
    pub const ACCESS: u64 = 21;
    pub const SCHED_YIELD: u64 = 24;
    pub const MSYNC: u64 = 26;
    pub const DUP: u64 = 32;
    pub const DUP2: u64 = 33;
    pub const NANOSLEEP: u64 = 35;
    pub const GETPID: u64 = 39;
    pub const SOCKET: u64 = 41;
    pub const CONNECT: u64 = 42;
    pub const ACCEPT: u64 = 43;
    pub const SENDTO: u64 = 44;
    pub const RECVFROM: u64 = 45;
    pub const SENDMSG: u64 = 46;
    pub const RECVMSG: u64 = 47;
    pub const SAEOS_SHM_CREATE: u64 = 0x5341_0001;
    pub const SHUTDOWN: u64 = 48;
    pub const BIND: u64 = 49;
    pub const LISTEN: u64 = 50;
    pub const GETSOCKNAME: u64 = 51;
    pub const GETPEERNAME: u64 = 52;
    pub const SOCKETPAIR: u64 = 53;
    pub const GETSOCKOPT: u64 = 55;
    pub const SETSOCKOPT: u64 = 54;
    pub const CLONE: u64 = 56;
    pub const FORK: u64 = 57;
    pub const EXECVE: u64 = 59;
    pub const WAIT4: u64 = 61;
    pub const KILL: u64 = 62;
    pub const FCNTL: u64 = 72;
    pub const FLOCK: u64 = 73;
    pub const FSYNC: u64 = 74;
    pub const FDATASYNC: u64 = 75;
    pub const FTRUNCATE: u64 = 77;
    pub const GETCWD: u64 = 79;
    pub const CHDIR: u64 = 80;
    pub const FCHDIR: u64 = 81;
    pub const RENAME: u64 = 82;
    pub const MKDIR: u64 = 83;
    pub const RMDIR: u64 = 84;
    pub const LINK: u64 = 86;
    pub const UNLINK: u64 = 87;
    pub const SYMLINK: u64 = 88;
    pub const READLINK: u64 = 89;
    pub const CHMOD: u64 = 90;
    pub const FCHMOD: u64 = 91;
    pub const CHOWN: u64 = 92;
    pub const FCHOWN: u64 = 93;
    pub const LCHOWN: u64 = 94;
    pub const UMASK: u64 = 95;
    pub const GETUID: u64 = 102;
    pub const GETGID: u64 = 104;
    pub const SETUID: u64 = 105;
    pub const SETGID: u64 = 106;
    pub const GETEUID: u64 = 107;
    pub const GETEGID: u64 = 108;
    pub const SETPGID: u64 = 109;
    pub const GETPPID: u64 = 110;
    pub const SETSID: u64 = 112;
    pub const GETGROUPS: u64 = 115;
    pub const SETGROUPS: u64 = 116;
    pub const GETPGID: u64 = 121;
    pub const GETSID: u64 = 124;
    pub const STATFS: u64 = 137;
    pub const FSTATFS: u64 = 138;
    pub const GETDENTS64: u64 = 217;
    pub const SET_TID_ADDRESS: u64 = 218;
    pub const CLOCK_GETTIME: u64 = 228;
    pub const CLOCK_GETRES: u64 = 229;
    pub const CLOCK_NANOSLEEP: u64 = 230;
    pub const ARCH_PRCTL: u64 = 158;
    pub const SYNC: u64 = 162;
    pub const MOUNT: u64 = 165;
    pub const UMOUNT2: u64 = 166;
    pub const GETTID: u64 = 186;
    pub const FUTEX: u64 = 202;
    pub const EXIT: u64 = 60;
    pub const EXIT_GROUP: u64 = 231;
    pub const EPOLL_WAIT: u64 = 232;
    pub const EPOLL_CTL: u64 = 233;
    pub const TGKILL: u64 = 234;
    pub const UTIMES: u64 = 235;
    pub const OPENAT: u64 = 257;
    pub const MKDIRAT: u64 = 258;
    pub const FCHOWNAT: u64 = 260;
    pub const NEWFSTATAT: u64 = 262;
    pub const UNLINKAT: u64 = 263;
    pub const RENAMEAT: u64 = 264;
    pub const LINKAT: u64 = 265;
    pub const SYMLINKAT: u64 = 266;
    pub const READLINKAT: u64 = 267;
    pub const FCHMODAT: u64 = 268;
    pub const FACCESSAT: u64 = 269;
    pub const PSELECT6: u64 = 270;
    pub const UTIMENSAT: u64 = 280;
    pub const EPOLL_PWAIT: u64 = 281;
    pub const TIMERFD_CREATE: u64 = 283;
    pub const TIMERFD_SETTIME: u64 = 286;
    pub const TIMERFD_GETTIME: u64 = 287;
    pub const ACCEPT4: u64 = 288;
    pub const SIGNALFD4: u64 = 289;
    pub const EVENTFD2: u64 = 290;
    pub const EPOLL_CREATE1: u64 = 291;
    pub const PIPE2: u64 = 293;
    pub const GETCPU: u64 = 309;
    pub const MEMFD_CREATE: u64 = 319;
    pub const CLOSE_RANGE: u64 = 436;
}

/// Raw syscall: rax = number, args in rdi rsi rdx r10 r8 r9; the CPU
/// clobbers rcx and r11. Returns rax (negative errno on failure).
///
/// # Safety
/// Pointer arguments must be valid for what the syscall does with them.
pub unsafe fn syscall6(number: u64, args: [u64; 6]) -> i64 {
    let result: i64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") number as i64 => result,
            in("rdi") args[0],
            in("rsi") args[1],
            in("rdx") args[2],
            in("r10") args[3],
            in("r8") args[4],
            in("r9") args[5],
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    result
}

/// # Safety
/// As [`syscall6`].
pub unsafe fn syscall3(number: u64, a0: u64, a1: u64, a2: u64) -> i64 {
    unsafe { syscall6(number, [a0, a1, a2, 0, 0, 0]) }
}

pub fn write(fd: u32, bytes: &[u8]) -> i64 {
    unsafe {
        syscall3(
            nr::WRITE,
            u64::from(fd),
            bytes.as_ptr() as u64,
            bytes.len() as u64,
        )
    }
}

pub fn read(fd: u32, buffer: &mut [u8]) -> i64 {
    unsafe {
        syscall3(
            nr::READ,
            u64::from(fd),
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
        )
    }
}

/// `path` must end with a NUL byte.
pub fn open(path: &[u8], flags: u64) -> i64 {
    open_mode(path, flags, 0o644)
}

pub fn open_mode(path: &[u8], flags: u64, mode: u32) -> i64 {
    if path.last() != Some(&0) {
        return -22; // EINVAL
    }
    unsafe { syscall3(nr::OPEN, path.as_ptr() as u64, flags, u64::from(mode)) }
}

pub fn close_range(first: u32, last: u32) -> i64 {
    unsafe { syscall3(nr::CLOSE_RANGE, first.into(), last.into(), 0) }
}

pub fn close(fd: u32) -> i64 {
    unsafe { syscall3(nr::CLOSE, u64::from(fd), 0, 0) }
}

pub fn getpid() -> i64 {
    unsafe { syscall3(nr::GETPID, 0, 0, 0) }
}

/// The program break after asking for `address` (0: just report it).
pub fn brk(address: u64) -> u64 {
    unsafe { syscall3(nr::BRK, address, 0, 0) as u64 }
}

pub const PROT_NONE: u64 = 0;
pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const PROT_EXEC: u64 = 4;
pub const MAP_SHARED: u64 = 0x01;
pub const MAP_PRIVATE: u64 = 0x02;
pub const MAP_FIXED: u64 = 0x10;
pub const MAP_ANONYMOUS: u64 = 0x20;

/// Anonymous private memory: the address, or a negative errno.
pub fn mmap_anonymous(hint: u64, length: u64, protection: u64, extra_flags: u64) -> i64 {
    unsafe {
        syscall6(
            nr::MMAP,
            [
                hint,
                length,
                protection,
                MAP_PRIVATE | MAP_ANONYMOUS | extra_flags,
                u64::MAX,
                0,
            ],
        )
    }
}

/// `mmap` of a file (`MAP_SHARED` of a device such as `/dev/fb0`): the
/// address, or a negative errno.
pub fn mmap_file(length: u64, protection: u64, flags: u64, fd: u32, offset: u64) -> i64 {
    unsafe {
        syscall6(
            nr::MMAP,
            [0, length, protection, flags, u64::from(fd), offset],
        )
    }
}

pub fn munmap(address: u64, length: u64) -> i64 {
    unsafe { syscall3(nr::MUNMAP, address, length, 0) }
}

pub fn mprotect(address: u64, length: u64, protection: u64) -> i64 {
    unsafe { syscall3(nr::MPROTECT, address, length, protection) }
}

pub const ARCH_SET_FS: u64 = 0x1002;
pub const ARCH_GET_FS: u64 = 0x1003;

pub fn arch_prctl(code: u64, address: u64) -> i64 {
    unsafe { syscall3(nr::ARCH_PRCTL, code, address, 0) }
}

pub const O_RDONLY: u64 = crate::c_types::O_RDONLY as u64;
pub const O_WRONLY: u64 = crate::c_types::O_WRONLY as u64;
pub const O_RDWR: u64 = crate::c_types::O_RDWR as u64;
pub const O_CREAT: u64 = crate::c_types::O_CREAT as u64;
pub const O_TRUNC: u64 = crate::c_types::O_TRUNC as u64;
pub const O_DIRECTORY: u64 = crate::c_types::O_DIRECTORY as u64;
pub const O_CLOEXEC: u64 = crate::c_types::O_CLOEXEC as u64;

/// The child's pid in the parent, 0 in the child, or a negative errno.
pub fn fork() -> i64 {
    unsafe { syscall3(nr::FORK, 0, 0, 0) }
}

/// `path`, `argv` and `envp` entries must end with a NUL byte. Only
/// returns on failure (a negative errno).
pub fn execve(path: &[u8], argv: &[&[u8]], envp: &[&[u8]]) -> i64 {
    const MAX: usize = 32;
    if argv.len() >= MAX || envp.len() >= MAX {
        return -7; // E2BIG
    }
    let mut argv_pointers = [0u64; MAX];
    let mut envp_pointers = [0u64; MAX];
    for (slot, argument) in argv_pointers.iter_mut().zip(argv) {
        *slot = argument.as_ptr() as u64;
    }
    for (slot, variable) in envp_pointers.iter_mut().zip(envp) {
        *slot = variable.as_ptr() as u64;
    }
    unsafe {
        syscall3(
            nr::EXECVE,
            path.as_ptr() as u64,
            argv_pointers.as_ptr() as u64,
            envp_pointers.as_ptr() as u64,
        )
    }
}

pub const WNOHANG: u64 = crate::c_types::WNOHANG as u64;

/// `wait4(pid, &status, options, NULL)`: the collected child's pid (0 with
/// `WNOHANG` if none has exited), or a negative errno.
pub fn wait4(pid: i64, status: &mut i32, options: u64) -> i64 {
    unsafe {
        syscall6(
            nr::WAIT4,
            [pid as u64, status as *mut i32 as u64, options, 0, 0, 0],
        )
    }
}

/// Decoded `wait` status.
pub fn exited_with(status: i32) -> Option<i32> {
    (status & 0x7f == 0).then_some((status >> 8) & 0xff)
}

pub fn killed_by(status: i32) -> Option<i32> {
    (status & 0x7f != 0).then_some(status & 0x7f)
}

pub fn getppid() -> i64 {
    unsafe { syscall3(nr::GETPPID, 0, 0, 0) }
}

pub fn dup2(old: u32, new: u32) -> i64 {
    unsafe { syscall3(nr::DUP2, u64::from(old), u64::from(new), 0) }
}

/// `path` must end with a NUL byte.
pub fn chdir(path: &[u8]) -> i64 {
    unsafe { syscall3(nr::CHDIR, path.as_ptr() as u64, 0, 0) }
}

/// The length written (with the NUL), or a negative errno.
pub fn getcwd(buffer: &mut [u8]) -> i64 {
    unsafe {
        syscall3(
            nr::GETCWD,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
            0,
        )
    }
}

pub const TIOCGWINSZ: u64 = 0x5413;

/// `ioctl(fd, request, argument)`: 0 or a negative errno.
pub fn ioctl(fd: u32, request: u64, argument: u64) -> i64 {
    unsafe { syscall3(nr::IOCTL, u64::from(fd), request, argument) }
}

pub fn dup(fd: u32) -> i64 {
    unsafe { syscall3(nr::DUP, u64::from(fd), 0, 0) }
}

/// `lseek(fd, offset, whence)`: 0 = SET, 1 = CUR, 2 = END.
pub fn lseek(fd: u32, offset: i64, whence: u32) -> i64 {
    unsafe { syscall3(nr::LSEEK, u64::from(fd), offset as u64, u64::from(whence)) }
}

/// `stat` into a 144-byte `struct stat`; `path` ends with a NUL byte.
pub fn stat(path: &[u8], buffer: &mut [u8; 144]) -> i64 {
    unsafe {
        syscall3(
            nr::STAT,
            path.as_ptr() as u64,
            buffer.as_mut_ptr() as u64,
            0,
        )
    }
}

pub fn getdents64(fd: u32, buffer: &mut [u8]) -> i64 {
    unsafe {
        syscall3(
            nr::GETDENTS64,
            u64::from(fd),
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
        )
    }
}

/// `path` ends with a NUL byte.
pub fn mkdir(path: &[u8], mode: u32) -> i64 {
    unsafe { syscall3(nr::MKDIR, path.as_ptr() as u64, u64::from(mode), 0) }
}

pub fn rmdir(path: &[u8]) -> i64 {
    unsafe { syscall3(nr::RMDIR, path.as_ptr() as u64, 0, 0) }
}

pub fn unlink(path: &[u8]) -> i64 {
    unsafe { syscall3(nr::UNLINK, path.as_ptr() as u64, 0, 0) }
}

pub fn rename(old: &[u8], new: &[u8]) -> i64 {
    unsafe { syscall3(nr::RENAME, old.as_ptr() as u64, new.as_ptr() as u64, 0) }
}

/// End the process at once, without flushing buffered output (`_exit`).
pub fn exit_now(code: i32) -> ! {
    unsafe { syscall3(nr::EXIT_GROUP, code as u64, 0, 0) };
    // exit never returns; if it somehow did, never run on.
    unsafe { asm!("ud2", options(nomem, nostack, noreturn)) }
}

/// End only the calling thread (`SYS_EXIT`).
pub fn exit_thread(code: i32) -> ! {
    unsafe { syscall3(nr::EXIT, code as u64, 0, 0) };
    unsafe { asm!("ud2", options(nomem, nostack, noreturn)) }
}

pub fn gettid() -> i64 {
    unsafe { syscall3(nr::GETTID, 0, 0, 0) }
}

pub fn sched_yield() -> i64 {
    unsafe { syscall3(nr::SCHED_YIELD, 0, 0, 0) }
}

pub fn set_tid_address(tidptr: *mut u32) -> i64 {
    unsafe { syscall3(nr::SET_TID_ADDRESS, tidptr as u64, 0, 0) }
}

pub fn tgkill(tgid: i64, tid: i64, signal: i32) -> i64 {
    unsafe { syscall3(nr::TGKILL, tgid as u64, tid as u64, signal as u64) }
}

pub const CLONE_VM: u64 = 0x0000_0100;
pub const CLONE_FS: u64 = 0x0000_0200;
pub const CLONE_FILES: u64 = 0x0000_0400;
pub const CLONE_SIGHAND: u64 = 0x0000_0800;
pub const CLONE_THREAD: u64 = 0x0001_0000;
pub const CLONE_SYSVSEM: u64 = 0x0004_0000;
pub const CLONE_SETTLS: u64 = 0x0008_0000;
pub const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
pub const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
pub const CLONE_CHILD_SETTID: u64 = 0x0100_0000;

pub const FUTEX_WAIT: u64 = 0;
pub const FUTEX_WAKE: u64 = 1;
pub const FUTEX_PRIVATE_FLAG: u64 = 128;
pub const FUTEX_WAIT_PRIVATE: u64 = FUTEX_WAIT | FUTEX_PRIVATE_FLAG;
pub const FUTEX_WAKE_PRIVATE: u64 = FUTEX_WAKE | FUTEX_PRIVATE_FLAG;

#[repr(C)]
struct RawTimespec {
    tv_sec: i64,
    tv_nsec: i64,
}

/// Block while `*uaddr == expected`, optionally timing out after `timeout_ns`.
pub fn futex_wait(
    uaddr: &core::sync::atomic::AtomicU32,
    expected: u32,
    timeout_ns: Option<u64>,
) -> i64 {
    let ts = timeout_ns.map(|ns| RawTimespec {
        tv_sec: (ns / 1_000_000_000) as i64,
        tv_nsec: (ns % 1_000_000_000) as i64,
    });
    let ts_ptr = match &ts {
        Some(spec) => spec as *const RawTimespec as u64,
        None => 0,
    };
    unsafe {
        syscall6(
            nr::FUTEX,
            [
                uaddr as *const core::sync::atomic::AtomicU32 as u64,
                FUTEX_WAIT_PRIVATE,
                u64::from(expected),
                ts_ptr,
                0,
                0,
            ],
        )
    }
}

/// Wake up to `max_wake` waiters parked on `uaddr`.
pub fn futex_wake(uaddr: &core::sync::atomic::AtomicU32, max_wake: u32) -> i64 {
    unsafe {
        syscall6(
            nr::FUTEX,
            [
                uaddr as *const core::sync::atomic::AtomicU32 as u64,
                FUTEX_WAKE_PRIVATE,
                u64::from(max_wake),
                0,
                0,
                0,
            ],
        )
    }
}

/// Spawn a new thread sharing the current address space, entering `entry(arg)`
/// on `child_stack_top`. Returns the new TID to the parent, or a negative errno.
///
/// # Safety
/// `child_stack_top` must point to the high end of a writable stack of at least
/// 16 bytes, `tls` must be a valid TLS thread pointer when `CLONE_SETTLS` is
/// set, and `parent_tidptr`/`child_tidptr` must be valid when their respective
/// `CLONE_*` flags are set.
#[allow(clippy::too_many_arguments)]
pub unsafe fn clone_thread(
    flags: u64,
    child_stack_top: *mut u8,
    parent_tidptr: *mut u32,
    child_tidptr: *mut u32,
    tls: u64,
    entry: extern "C" fn(*mut u8) -> !,
    arg: *mut u8,
) -> i64 {
    let sp = (child_stack_top as usize) & !15usize;
    let child_sp = (sp - 16) as *mut u64;
    unsafe {
        child_sp.write(arg as u64);
        child_sp.add(1).write(entry as usize as u64);
    }
    let result: i64;
    unsafe {
        asm!(
            "syscall",
            "test rax, rax",
            "jnz 2f",
            "xor ebp, ebp",
            "pop rdi",
            "pop rax",
            "call rax",
            "mov eax, 60",
            "xor edi, edi",
            "syscall",
            "ud2",
            "2:",
            inlateout("rax") nr::CLONE as i64 => result,
            in("rdi") flags,
            in("rsi") child_sp as u64,
            in("rdx") parent_tidptr as u64,
            in("r10") child_tidptr as u64,
            in("r8") tls,
            lateout("rcx") _,
            lateout("r11") _,
        );
    }
    result
}
