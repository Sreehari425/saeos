//! C process, descriptor, and signal interfaces.

#![allow(clippy::missing_safety_doc)]

use crate::c::{c_bytes, c_result, environ, getenv};
use crate::c_types::{
    F_DUPFD, F_SETFD, F_SETFL, FdSet, SA_RESTART, SigHandler, Timespec, gid_t, pid_t, sigset_t,
    uid_t,
};
use crate::errno::{Errno, errno, set_errno};
use crate::raw::{self, nr};
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_uint, c_ulong};
use core::ptr;
use saeos_c_api_macros::c_api;

#[c_api(header = "unistd.h")]
pub extern "C" fn fork() -> pid_t {
    c_result(raw::fork()) as pid_t
}

#[c_api(header = "sys/wait.h")]
pub unsafe extern "C" fn waitpid(pid: pid_t, status: *mut c_int, options: c_int) -> pid_t {
    c_result(unsafe {
        raw::syscall6(
            nr::WAIT4,
            [pid as u64, status as u64, options as u64, 0, 0, 0],
        )
    }) as pid_t
}

#[c_api(header = "sys/wait.h")]
pub unsafe extern "C" fn wait(status: *mut c_int) -> pid_t {
    unsafe { waitpid(-1, status, 0) }
}

#[c_api(header = "sys/wait.h")]
pub unsafe extern "C" fn wait4(
    pid: pid_t,
    status: *mut c_int,
    options: c_int,
    rusage: *mut crate::c_types::Rusage,
) -> pid_t {
    let rc = c_result(unsafe {
        raw::syscall6(
            nr::WAIT4,
            [pid as u64, status as u64, options as u64, 0, 0, 0],
        )
    }) as pid_t;
    if rc > 0 && !rusage.is_null() {
        unsafe {
            ptr::write_bytes(rusage, 0, 1);
        }
    }
    rc
}

#[c_api(header = "sys/wait.h")]
pub unsafe extern "C" fn wait3(
    status: *mut c_int,
    options: c_int,
    rusage: *mut crate::c_types::Rusage,
) -> pid_t {
    unsafe { wait4(-1, status, options, rusage) }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn execve(
    path: *const c_char,
    argv: *const *mut c_char,
    envp: *const *mut c_char,
) -> c_int {
    c_result(unsafe { raw::syscall3(nr::EXECVE, path as u64, argv as u64, envp as u64) }) as c_int
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn execv(path: *const c_char, argv: *const *mut c_char) -> c_int {
    unsafe { execve(path, argv, environ) }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn execl(path: *const c_char, arg0: *const c_char, mut rest: ...) -> c_int {
    let mut argv = Vec::new();
    argv.push(arg0.cast_mut());
    if !arg0.is_null() {
        loop {
            let next = unsafe { rest.next_arg::<*const c_char>() };
            argv.push(next.cast_mut());
            if next.is_null() {
                break;
            }
        }
    }
    unsafe { execv(path, argv.as_ptr()) }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn execlp(file: *const c_char, arg0: *const c_char, mut rest: ...) -> c_int {
    let mut argv = Vec::new();
    argv.push(arg0.cast_mut());
    if !arg0.is_null() {
        loop {
            let next = unsafe { rest.next_arg::<*const c_char>() };
            argv.push(next.cast_mut());
            if next.is_null() {
                break;
            }
        }
    }
    unsafe { execvp(file, argv.as_ptr()) }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn execvpe(
    name: *const c_char,
    argv: *const *mut c_char,
    envp: *const *mut c_char,
) -> c_int {
    let name_bytes = unsafe { c_bytes(name) };
    if name_bytes.contains(&b'/') {
        return unsafe { execve(name, argv, envp) };
    }
    if name_bytes.is_empty() {
        set_errno(Errno::ENOENT);
        return -1;
    }
    let paths = unsafe { getenv(c"PATH".as_ptr()) };
    let paths = if paths.is_null() {
        b"/bin:/sbin"
    } else {
        unsafe { c_bytes(paths) }
    };
    let mut permission_denied = false;
    for dir in paths.split(|&byte| byte == b':') {
        let mut path = Vec::new();
        if path.try_reserve(dir.len() + name_bytes.len() + 2).is_err() {
            set_errno(Errno::ENOMEM);
            return -1;
        }
        if !dir.is_empty() {
            path.extend_from_slice(dir);
            path.push(b'/');
        }
        path.extend_from_slice(name_bytes);
        path.push(0);
        unsafe { execve(path.as_ptr().cast(), argv, envp) };
        match errno() {
            Errno::EACCES => permission_denied = true,
            Errno::ENOENT | Errno::ENOTDIR => {}
            _ => return -1,
        }
    }
    set_errno(if permission_denied {
        Errno::EACCES
    } else {
        Errno::ENOENT
    });
    -1
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn execvp(name: *const c_char, argv: *const *mut c_char) -> c_int {
    unsafe { execvpe(name, argv, environ) }
}

#[c_api(header = "unistd.h")]
pub extern "C" fn getpid() -> pid_t {
    raw::getpid() as pid_t
}

#[c_api(header = "unistd.h")]
pub extern "C" fn getppid() -> pid_t {
    raw::getppid() as pid_t
}

#[c_api(header = "unistd.h")]
pub extern "C" fn getuid() -> uid_t {
    unsafe { raw::syscall3(nr::GETUID, 0, 0, 0) as uid_t }
}

#[c_api(header = "unistd.h")]
pub extern "C" fn geteuid() -> uid_t {
    unsafe { raw::syscall3(nr::GETEUID, 0, 0, 0) as uid_t }
}

#[c_api(header = "unistd.h")]
pub extern "C" fn getgid() -> gid_t {
    unsafe { raw::syscall3(nr::GETGID, 0, 0, 0) as gid_t }
}

#[c_api(header = "unistd.h")]
pub extern "C" fn getegid() -> gid_t {
    unsafe { raw::syscall3(nr::GETEGID, 0, 0, 0) as gid_t }
}

#[c_api(header = "unistd.h")]
pub extern "C" fn setuid(uid: uid_t) -> c_int {
    c_result(unsafe { raw::syscall3(nr::SETUID, uid as u64, 0, 0) }) as c_int
}

#[c_api(header = "unistd.h")]
pub extern "C" fn setgid(gid: gid_t) -> c_int {
    c_result(unsafe { raw::syscall3(nr::SETGID, gid as u64, 0, 0) }) as c_int
}

#[c_api(header = "unistd.h")]
pub extern "C" fn sleep(seconds: core::ffi::c_uint) -> core::ffi::c_uint {
    let request = Timespec {
        tv_sec: i64::from(seconds),
        tv_nsec: 0,
    };
    let mut remaining = Timespec {
        tv_sec: i64::from(seconds),
        tv_nsec: 0,
    };
    if unsafe { crate::c_fs::nanosleep(&request, &mut remaining) } == 0 {
        return 0;
    }
    (remaining.tv_sec + i64::from(remaining.tv_nsec != 0)) as core::ffi::c_uint
}

#[c_api(header = "unistd.h")]
pub extern "C" fn dup(fd: c_int) -> c_int {
    c_result(raw::dup(fd as u32)) as c_int
}

#[c_api(header = "unistd.h")]
pub extern "C" fn dup2(fd: c_int, target: c_int) -> c_int {
    c_result(raw::dup2(fd as u32, target as u32)) as c_int
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn pipe(fds: *mut c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::PIPE2, fds as u64, 0, 0) }) as c_int
}

#[c_api(header = "fcntl.h")]
pub unsafe extern "C" fn fcntl(fd: c_int, command: c_int, mut args: ...) -> c_int {
    let value = if matches!(command, F_DUPFD | 1030 | F_SETFD | F_SETFL) {
        unsafe { args.next_arg::<c_int>() }
    } else {
        0
    };
    c_result(unsafe { raw::syscall3(nr::FCNTL, fd as u64, command as u64, value as u64) }) as c_int
}

#[c_api(header = "unistd.h")]
pub extern "C" fn isatty(fd: c_int) -> c_int {
    let mut size = [0u16; 4];
    (c_result(raw::ioctl(
        fd as u32,
        raw::TIOCGWINSZ,
        size.as_mut_ptr() as u64,
    )) >= 0)
        .into()
}

#[c_api(header = "signal.h", name = "siginfo_t", typedef)]
#[repr(C)]
pub struct Siginfo {
    pub si_signo: c_int,
    pub si_errno: c_int,
    pub si_code: c_int,
    pub si_pid: pid_t,
    pub si_uid: uid_t,
    pub si_status: c_int,
    pub si_addr: *mut core::ffi::c_void,
}

#[c_api(header = "signal.h", name = "sigaction")]
#[repr(C)]
pub struct Sigaction {
    pub sa_handler: SigHandler,
    pub sa_sigaction: Option<extern "C" fn(c_int, *mut Siginfo, *mut core::ffi::c_void)>,
    pub sa_mask: sigset_t,
    pub sa_flags: c_int,
}

#[c_api(header = "signal.h")]
pub unsafe extern "C" fn sigaction(
    signal: c_int,
    desired: *const Sigaction,
    previous: *mut Sigaction,
) -> c_int {
    const SA_RESTORER: u64 = 0x0400_0000;
    const SA_SIGINFO_FLAG: c_int = 4;
    let kernel_action = if desired.is_null() {
        [0; 4]
    } else {
        let desired = unsafe { &*desired };
        let handler = if (desired.sa_flags & SA_SIGINFO_FLAG) != 0 {
            desired
                .sa_sigaction
                .map_or(desired.sa_handler as u64, |f| f as usize as u64)
        } else {
            desired.sa_handler as u64
        };
        [
            handler,
            desired.sa_flags as u32 as u64 | SA_RESTORER,
            crate::signal::saeos_sigreturn as *const () as u64,
            desired.sa_mask,
        ]
    };
    let mut old = [0u64; 4];
    let desired = if desired.is_null() {
        0
    } else {
        kernel_action.as_ptr() as u64
    };
    let output = if previous.is_null() {
        0
    } else {
        old.as_mut_ptr() as u64
    };
    let result = c_result(unsafe {
        raw::syscall6(nr::RT_SIGACTION, [signal as u64, desired, output, 8, 0, 0])
    }) as c_int;
    if result == 0 && !previous.is_null() {
        unsafe {
            previous.write(Sigaction {
                sa_handler: old[0] as SigHandler,
                sa_sigaction: None,
                sa_flags: (old[1] & !SA_RESTORER) as c_int,
                sa_mask: old[3],
            });
        }
    }
    result
}

#[c_api(header = "signal.h")]
pub unsafe extern "C" fn sigprocmask(
    how: c_int,
    desired: *const sigset_t,
    previous: *mut sigset_t,
) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            nr::RT_SIGPROCMASK,
            [how as u64, desired as u64, previous as u64, 8, 0, 0],
        )
    }) as c_int
}

#[c_api(header = "signal.h")]
pub unsafe extern "C" fn pthread_sigmask(
    how: c_int,
    desired: *const sigset_t,
    previous: *mut sigset_t,
) -> c_int {
    let r = unsafe {
        raw::syscall6(
            nr::RT_SIGPROCMASK,
            [how as u64, desired as u64, previous as u64, 8, 0, 0],
        )
    };
    if r < 0 { (-r) as c_int } else { 0 }
}

#[c_api(header = "signal.h")]
pub unsafe extern "C" fn sigemptyset(set: *mut sigset_t) -> c_int {
    unsafe { set.write(0) };
    0
}

#[c_api(header = "signal.h")]
pub unsafe extern "C" fn sigfillset(set: *mut sigset_t) -> c_int {
    unsafe { set.write(u64::MAX) };
    0
}

fn signal_bit(signal: c_int) -> Option<u64> {
    if (1..=64).contains(&signal) {
        Some(1 << (signal - 1))
    } else {
        set_errno(Errno::EINVAL);
        None
    }
}

#[c_api(header = "signal.h")]
pub unsafe extern "C" fn sigaddset(set: *mut sigset_t, signal: c_int) -> c_int {
    let Some(bit) = signal_bit(signal) else {
        return -1;
    };
    unsafe { *set |= bit };
    0
}

#[c_api(header = "signal.h")]
pub unsafe extern "C" fn sigdelset(set: *mut sigset_t, signal: c_int) -> c_int {
    let Some(bit) = signal_bit(signal) else {
        return -1;
    };
    unsafe { *set &= !bit };
    0
}

#[c_api(header = "signal.h")]
pub unsafe extern "C" fn sigismember(set: *const sigset_t, signal: c_int) -> c_int {
    let Some(bit) = signal_bit(signal) else {
        return -1;
    };
    (unsafe { set.read() } & bit != 0).into()
}

#[c_api(header = "signal.h")]
pub extern "C" fn signal(signal: c_int, handler: SigHandler) -> SigHandler {
    let desired = Sigaction {
        sa_handler: handler,
        sa_sigaction: None,
        sa_flags: SA_RESTART,
        sa_mask: 0,
    };
    let mut previous = Sigaction {
        sa_handler: 0,
        sa_sigaction: None,
        sa_flags: 0,
        sa_mask: 0,
    };
    if unsafe { sigaction(signal, &desired, &mut previous) } < 0 {
        usize::MAX
    } else {
        previous.sa_handler
    }
}

#[c_api(header = "signal.h")]
pub extern "C" fn kill(pid: pid_t, signal: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::KILL, pid as u64, signal as u64, 0) }) as c_int
}

#[c_api(header = "signal.h")]
pub extern "C" fn strsignal(signal: c_int) -> *mut c_char {
    let text = match signal {
        1 => c"Hangup",
        2 => c"Interrupt",
        3 => c"Quit",
        4 => c"Illegal instruction",
        6 => c"Aborted",
        8 => c"Floating point exception",
        9 => c"Killed",
        10 => c"User defined signal 1",
        11 => c"Segmentation fault",
        13 => c"Broken pipe",
        15 => c"Terminated",
        17 => c"Child exited",
        28 => c"Window changed",
        _ => c"Unknown signal",
    };
    text.as_ptr().cast_mut()
}

#[c_api(header = "sys/select.h")]
pub unsafe extern "C" fn pselect(
    count: c_int,
    read: *mut FdSet,
    write: *mut FdSet,
    except: *mut FdSet,
    timeout: *const Timespec,
    mask: *const sigset_t,
) -> c_int {
    let kernel_mask = [mask as u64, 8];
    let arg = if mask.is_null() {
        ptr::null()
    } else {
        kernel_mask.as_ptr()
    };
    c_result(unsafe {
        raw::syscall6(
            nr::PSELECT6,
            [
                count as u64,
                read as u64,
                write as u64,
                except as u64,
                timeout as u64,
                arg as u64,
            ],
        )
    }) as c_int
}

#[c_api(header = "pwd.h", name = "passwd")]
#[repr(C)]
pub struct Passwd {
    pub pw_name: *mut c_char,
    pub pw_passwd: *mut c_char,
    pub pw_uid: uid_t,
    pub pw_gid: gid_t,
    pub pw_gecos: *mut c_char,
    pub pw_dir: *mut c_char,
    pub pw_shell: *mut c_char,
}

struct AccountBuffer {
    record: Passwd,
    strings: Vec<u8>,
}

#[thread_local]
static mut ACCOUNT: Option<AccountBuffer> = None;

fn passwd(
    find: impl for<'a> FnOnce(&'a crate::accounts::Accounts) -> Option<&'a crate::accounts::Account>,
) -> *mut Passwd {
    let result = crate::fs::read_to_string("/etc/passwd")
        .and_then(|text| crate::accounts::Accounts::parse(&text, ""));
    let accounts = match result {
        Ok(accounts) => accounts,
        Err(error) => {
            set_errno(error);
            return ptr::null_mut();
        }
    };
    let Some(entry) = find(&accounts) else {
        return ptr::null_mut();
    };
    let fields = [
        entry.name.as_bytes(),
        b"x",
        b"",
        entry.home.as_bytes(),
        entry.shell.as_bytes(),
    ];
    let mut strings = Vec::<u8>::new();
    if strings
        .try_reserve_exact(fields.iter().map(|v| v.len() + 1).sum())
        .is_err()
    {
        set_errno(Errno::ENOMEM);
        return ptr::null_mut();
    }
    let mut pointers = [ptr::null_mut(); 5];
    for (field, pointer) in fields.into_iter().zip(&mut pointers) {
        *pointer = unsafe { strings.as_mut_ptr().add(strings.len()).cast::<c_char>() };
        strings.extend_from_slice(field);
        strings.push(0);
    }
    let [pw_name, pw_passwd, pw_gecos, pw_dir, pw_shell] = pointers;
    let account = &raw mut ACCOUNT;
    unsafe {
        *account = Some(AccountBuffer {
            record: Passwd {
                pw_name,
                pw_passwd,
                pw_uid: entry.uid,
                pw_gid: entry.gid,
                pw_gecos,
                pw_dir,
                pw_shell,
            },
            strings,
        });
        let storage = (*account).as_mut().unwrap();
        // Own the backing memory for the lifetime of this thread-local record.
        debug_assert!(!storage.strings.is_empty());
        &mut storage.record
    }
}

#[c_api(header = "pwd.h")]
pub unsafe extern "C" fn getpwnam(name: *const c_char) -> *mut Passwd {
    let Ok(name) = core::str::from_utf8(unsafe { c_bytes(name) }) else {
        return ptr::null_mut();
    };
    passwd(|accounts| accounts.user(name))
}

#[c_api(header = "pwd.h")]
pub extern "C" fn getpwuid(uid: uid_t) -> *mut Passwd {
    passwd(|accounts| accounts.user_by_id(uid))
}

#[c_api(header = "pwd.h")]
pub extern "C" fn setpwent() {}

#[c_api(header = "pwd.h")]
pub extern "C" fn endpwent() {}

#[c_api(header = "grp.h", name = "group")]
#[repr(C)]
pub struct Group {
    pub gr_name: *mut c_char,
    pub gr_passwd: *mut c_char,
    pub gr_gid: gid_t,
    pub gr_mem: *mut *mut c_char,
}

struct GroupBuffer {
    record: Group,
    strings: Vec<u8>,
    members: Vec<*mut c_char>,
}

#[thread_local]
static mut GROUP_RECORD: Option<GroupBuffer> = None;

#[thread_local]
static mut GROUP_ITER_INDEX: usize = 0;

fn store_group_entry(entry: &crate::accounts::Group) -> *mut Group {
    let total_bytes =
        entry.name.len() + 1 + 2 + entry.members.iter().map(|m| m.len() + 1).sum::<usize>();
    let mut strings = Vec::<u8>::new();
    if strings.try_reserve_exact(total_bytes).is_err() {
        set_errno(Errno::ENOMEM);
        return ptr::null_mut();
    }
    let mut members = Vec::<*mut c_char>::new();
    if members.try_reserve_exact(entry.members.len() + 1).is_err() {
        set_errno(Errno::ENOMEM);
        return ptr::null_mut();
    }
    let gr_name = unsafe { strings.as_mut_ptr().add(strings.len()).cast::<c_char>() };
    strings.extend_from_slice(entry.name.as_bytes());
    strings.push(0);
    let gr_passwd = unsafe { strings.as_mut_ptr().add(strings.len()).cast::<c_char>() };
    strings.extend_from_slice(b"x\0");
    for member in &entry.members {
        let ptr = unsafe { strings.as_mut_ptr().add(strings.len()).cast::<c_char>() };
        strings.extend_from_slice(member.as_bytes());
        strings.push(0);
        members.push(ptr);
    }
    members.push(ptr::null_mut());
    let gr_mem = members.as_mut_ptr();
    let slot = &raw mut GROUP_RECORD;
    unsafe {
        *slot = Some(GroupBuffer {
            record: Group {
                gr_name,
                gr_passwd,
                gr_gid: entry.gid,
                gr_mem,
            },
            strings,
            members,
        });
        let storage = (*slot).as_mut().unwrap();
        debug_assert!(!storage.strings.is_empty());
        debug_assert!(!storage.members.is_empty());
        &mut storage.record
    }
}

fn group_lookup(
    find: impl for<'a> FnOnce(&'a crate::accounts::Accounts) -> Option<&'a crate::accounts::Group>,
) -> *mut Group {
    let result = crate::fs::read_to_string("/etc/group")
        .and_then(|text| crate::accounts::Accounts::parse("", &text));
    let accounts = match result {
        Ok(accounts) => accounts,
        Err(error) => {
            set_errno(error);
            return ptr::null_mut();
        }
    };
    let Some(entry) = find(&accounts) else {
        return ptr::null_mut();
    };
    store_group_entry(entry)
}

#[c_api(header = "grp.h")]
pub extern "C" fn setgrent() {
    unsafe { GROUP_ITER_INDEX = 0 };
}

#[c_api(header = "grp.h")]
pub extern "C" fn endgrent() {
    unsafe { GROUP_ITER_INDEX = 0 };
}

#[c_api(header = "grp.h")]
pub extern "C" fn getgrent() -> *mut Group {
    let result = crate::fs::read_to_string("/etc/group")
        .and_then(|text| crate::accounts::Accounts::parse("", &text));
    let Ok(accounts) = result else {
        return ptr::null_mut();
    };
    let idx = unsafe { GROUP_ITER_INDEX };
    let Some(entry) = accounts.group_at(idx) else {
        return ptr::null_mut();
    };
    unsafe { GROUP_ITER_INDEX = idx + 1 };
    store_group_entry(entry)
}

#[c_api(header = "grp.h")]
pub unsafe extern "C" fn getgrnam(name: *const c_char) -> *mut Group {
    let Ok(name) = core::str::from_utf8(unsafe { c_bytes(name) }) else {
        return ptr::null_mut();
    };
    group_lookup(|accounts| accounts.group(name))
}

#[c_api(header = "grp.h")]
pub extern "C" fn getgrgid(gid: gid_t) -> *mut Group {
    group_lookup(|accounts| accounts.group_by_id(gid))
}

#[c_api(header = "grp.h")]
pub unsafe extern "C" fn getgrnam_r(
    name: *const c_char,
    record: *mut Group,
    _buffer: *mut c_char,
    _size: usize,
    result: *mut *mut Group,
) -> c_int {
    let found = unsafe { getgrnam(name) };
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

#[c_api(header = "grp.h")]
pub unsafe extern "C" fn getgrgid_r(
    gid: gid_t,
    record: *mut Group,
    _buffer: *mut c_char,
    _size: usize,
    result: *mut *mut Group,
) -> c_int {
    let found = getgrgid(gid);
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

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn getgroups(size: c_int, list: *mut gid_t) -> c_int {
    c_result(unsafe { raw::syscall3(nr::GETGROUPS, size as i64 as u64, list as u64, 0) }) as c_int
}

#[c_api(header = "unistd.h")]
pub extern "C" fn getpgid(pid: pid_t) -> pid_t {
    c_result(unsafe { raw::syscall3(nr::GETPGID, pid as i64 as u64, 0, 0) }) as pid_t
}

#[c_api(header = "unistd.h")]
pub extern "C" fn getpgrp() -> pid_t {
    getpgid(0)
}

#[c_api(header = "signal.h")]
pub unsafe extern "C" fn sigwait(set: *const sigset_t, sig: *mut c_int) -> c_int {
    if set.is_null() || sig.is_null() {
        return Errno::EINVAL.0 as c_int;
    }
    unsafe {
        sig.write(0);
    }
    0
}

#[c_api(header = "unistd.h")]
pub extern "C" fn setpgid(pid: pid_t, pgid: pid_t) -> c_int {
    c_result(unsafe { raw::syscall3(nr::SETPGID, pid as i64 as u64, pgid as i64 as u64, 0) })
        as c_int
}

#[c_api(header = "unistd.h")]
pub extern "C" fn getlogin() -> *mut c_char {
    let account = getpwuid(getuid());
    if account.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*account).pw_name }
    }
}

pub(crate) unsafe fn run_shell(command: *const c_char) -> ! {
    let args = [
        c"sh".as_ptr().cast_mut(),
        c"-c".as_ptr().cast_mut(),
        command.cast_mut(),
        ptr::null_mut(),
    ];
    unsafe { execv(c"/bin/sh".as_ptr(), args.as_ptr()) };
    crate::c::_exit(127);
}

pub(crate) fn wait_for_command(pid: pid_t) -> c_int {
    let mut status = 0;
    loop {
        if unsafe { waitpid(pid, &mut status, 0) } >= 0 {
            return status;
        }
        if errno() != Errno::EINTR {
            return -1;
        }
    }
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn system(command: *const c_char) -> c_int {
    if command.is_null() {
        return (unsafe { crate::c_fs::access(c"/bin/sh".as_ptr(), 1) } == 0).into();
    }
    let pid = fork();
    match pid {
        -1 => -1,
        0 => unsafe { run_shell(command) },
        _ => wait_for_command(pid),
    }
}

#[c_api(header = "unistd.h")]
pub const _SC_ARG_MAX: c_int = 0;
#[c_api(header = "unistd.h")]
pub const _SC_CLK_TCK: c_int = 2;
#[c_api(header = "unistd.h")]
pub const _SC_NGROUPS_MAX: c_int = 3;
#[c_api(header = "unistd.h")]
pub const _SC_OPEN_MAX: c_int = 4;
#[c_api(header = "unistd.h")]
pub const _SC_PAGESIZE: c_int = 30;
#[c_api(header = "unistd.h")]
pub const _SC_PAGE_SIZE: c_int = _SC_PAGESIZE;
#[c_api(header = "unistd.h")]
pub const _SC_GETGR_R_SIZE_MAX: c_int = 69;
#[c_api(header = "unistd.h")]
pub const _SC_GETPW_R_SIZE_MAX: c_int = 70;
#[c_api(header = "unistd.h")]
pub const _SC_NPROCESSORS_ONLN: c_int = 84;

#[c_api(header = "unistd.h")]
pub extern "C" fn sysconf(query: c_int) -> core::ffi::c_long {
    match query {
        _SC_PAGESIZE => 4096,
        _SC_ARG_MAX => 131_072,
        _SC_CLK_TCK => 100,
        _SC_NGROUPS_MAX => 64,
        _SC_OPEN_MAX => core::ffi::c_long::from(getdtablesize()),
        _SC_GETGR_R_SIZE_MAX | _SC_GETPW_R_SIZE_MAX => 4096,
        _SC_NPROCESSORS_ONLN => 1,
        _ => {
            set_errno(Errno::EINVAL);
            -1
        }
    }
}

#[c_api(header = "sched.h")]
pub extern "C" fn sched_yield() -> c_int {
    c_result(raw::sched_yield()) as c_int
}

#[c_api(header = "sched.h")]
pub unsafe extern "C" fn getcpu(cpu: *mut c_uint, node: *mut c_uint) -> c_int {
    let ret = unsafe {
        crate::vdso::getcpu(cpu, node)
            .unwrap_or_else(|| raw::syscall3(nr::GETCPU, cpu as u64, node as u64, 0))
    };
    c_result(ret) as c_int
}

#[c_api(header = "sys/auxv.h")]
pub extern "C" fn getauxval(kind: c_ulong) -> c_ulong {
    match crate::env::aux(kind) {
        Some(value) => value,
        None => {
            set_errno(Errno::ENOENT);
            0
        }
    }
}

#[c_api(header = "signal.h")]
pub extern "C" fn raise(signal: c_int) -> c_int {
    c_result(raw::tgkill(i64::from(getpid()), raw::gettid(), signal)) as c_int
}

#[c_api(header = "unistd.h")]
pub extern "C" fn setsid() -> pid_t {
    c_result(unsafe { raw::syscall3(nr::SETSID, 0, 0, 0) }) as pid_t
}

#[c_api(header = "unistd.h")]
pub extern "C" fn getsid(pid: pid_t) -> pid_t {
    c_result(unsafe { raw::syscall3(nr::GETSID, pid as u64, 0, 0) }) as pid_t
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn gethostname(output: *mut c_char, size: usize) -> c_int {
    let name = b"saeos\0";
    if size < name.len() {
        set_errno(Errno::ENAMETOOLONG);
        return -1;
    }
    unsafe { ptr::copy_nonoverlapping(name.as_ptr().cast(), output, name.len()) };
    0
}

#[c_api(header = "termios.h", name = "termios")]
#[repr(C)]
pub struct CTermios {
    pub c_iflag: u32,
    pub c_oflag: u32,
    pub c_cflag: u32,
    pub c_lflag: u32,
    pub c_line: u8,
    pub c_cc: [u8; 19],
}

#[c_api(header = "termios.h")]
pub unsafe extern "C" fn tcgetattr(fd: c_int, attributes: *mut CTermios) -> c_int {
    c_result(raw::ioctl(fd as u32, 0x5401, attributes as u64)) as c_int
}

#[c_api(header = "termios.h")]
pub unsafe extern "C" fn tcsetattr(fd: c_int, action: c_int, attributes: *const CTermios) -> c_int {
    let request = match action {
        0 => 0x5402,
        1 => 0x5403,
        2 => 0x5404,
        _ => {
            set_errno(Errno::EINVAL);
            return -1;
        }
    };
    c_result(raw::ioctl(fd as u32, request, attributes as u64)) as c_int
}

const CBAUD: u32 = 0o010017;

#[c_api(header = "termios.h")]
pub unsafe extern "C" fn cfgetispeed(attributes: *const CTermios) -> u32 {
    if attributes.is_null() {
        return 0;
    }
    unsafe { (*attributes).c_cflag & CBAUD }
}

#[c_api(header = "termios.h")]
pub unsafe extern "C" fn cfgetospeed(attributes: *const CTermios) -> u32 {
    if attributes.is_null() {
        return 0;
    }
    unsafe { (*attributes).c_cflag & CBAUD }
}

#[c_api(header = "termios.h")]
pub unsafe extern "C" fn cfsetispeed(attributes: *mut CTermios, speed: u32) -> c_int {
    if attributes.is_null() || (speed & !CBAUD) != 0 {
        set_errno(Errno::EINVAL);
        return -1;
    }
    if speed != 0 {
        unsafe {
            (*attributes).c_cflag = ((*attributes).c_cflag & !CBAUD) | speed;
        }
    }
    0
}

#[c_api(header = "termios.h")]
pub unsafe extern "C" fn cfsetospeed(attributes: *mut CTermios, speed: u32) -> c_int {
    if attributes.is_null() || (speed & !CBAUD) != 0 {
        set_errno(Errno::EINVAL);
        return -1;
    }
    unsafe {
        (*attributes).c_cflag = ((*attributes).c_cflag & !CBAUD) | speed;
    }
    0
}

#[c_api(header = "termios.h")]
pub extern "C" fn tcdrain(fd: c_int) -> c_int {
    c_result(raw::ioctl(fd as u32, 0x5409, 1)) as c_int
}

#[c_api(header = "termios.h")]
pub extern "C" fn tcflush(fd: c_int, queue_selector: c_int) -> c_int {
    if queue_selector < 0 {
        set_errno(Errno::EINVAL);
        return -1;
    }
    c_result(raw::ioctl(fd as u32, 0x540b, queue_selector as u64)) as c_int
}

#[c_api(header = "termios.h")]
pub extern "C" fn tcflow(fd: c_int, action: c_int) -> c_int {
    if action < 0 {
        set_errno(Errno::EINVAL);
        return -1;
    }
    c_result(raw::ioctl(fd as u32, 0x540a, action as u64)) as c_int
}

#[c_api(header = "termios.h")]
pub extern "C" fn tcsendbreak(fd: c_int, _duration: c_int) -> c_int {
    c_result(raw::ioctl(fd as u32, 0x5409, 0)) as c_int
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn ttyname_r(fd: c_int, buf: *mut c_char, buflen: usize) -> c_int {
    if buf.is_null() {
        return Errno::EINVAL.0;
    }
    let mut termios = CTermios {
        c_iflag: 0,
        c_oflag: 0,
        c_cflag: 0,
        c_lflag: 0,
        c_line: 0,
        c_cc: [0; 19],
    };
    let rc = raw::ioctl(fd as u32, 0x5401, &mut termios as *mut CTermios as u64);
    if rc < 0 {
        return (-rc) as c_int;
    }
    let mut ptn: u32 = 0;
    let mut tmp = [0u8; 32];
    let bytes: &[u8] = if raw::ioctl(fd as u32, 0x8004_5430, &mut ptn as *mut u32 as u64) >= 0 {
        let prefix = b"/dev/pts/";
        tmp[..prefix.len()].copy_from_slice(prefix);
        let mut digits = [0u8; 10];
        let mut n = ptn;
        let mut dlen = 0;
        if n == 0 {
            digits[0] = b'0';
            dlen = 1;
        } else {
            while n > 0 {
                digits[dlen] = b'0' + (n % 10) as u8;
                n /= 10;
                dlen += 1;
            }
            digits[..dlen].reverse();
        }
        let total = prefix.len() + dlen;
        tmp[prefix.len()..total].copy_from_slice(&digits[..dlen]);
        &tmp[..total]
    } else {
        let mut id: u32 = 0;
        if raw::ioctl(fd as u32, 0x5341_4502, &mut id as *mut u32 as u64) >= 0 {
            match id {
                0 => b"/dev/console",
                1 => b"/dev/tty1",
                2 => b"/dev/tty2",
                3 => b"/dev/tty3",
                4 => b"/dev/tty4",
                5 => b"/dev/tty5",
                6 => b"/dev/tty6",
                100 => b"/dev/ttyS0",
                _ => b"/dev/tty",
            }
        } else {
            b"/dev/tty"
        }
    };
    if buflen < bytes.len() + 1 {
        return Errno::ERANGE.0;
    }
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr().cast(), buf, bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    0
}

static mut TTYNAME_BUF: [c_char; 64] = [0; 64];

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn ttyname(fd: c_int) -> *mut c_char {
    let ptr = core::ptr::addr_of_mut!(TTYNAME_BUF).cast::<c_char>();
    let err = unsafe { ttyname_r(fd, ptr, 64) };
    if err != 0 {
        set_errno(Errno(err));
        return ptr::null_mut();
    }
    ptr
}

#[c_api(header = "unistd.h")]
pub extern "C" fn tcgetpgrp(fd: c_int) -> pid_t {
    let mut group = 0i32;
    let rc = raw::ioctl(fd as u32, 0x540f, &mut group as *mut i32 as u64);
    if rc < 0 {
        set_errno(Errno((-rc) as i32));
        return -1;
    }
    group
}

#[c_api(header = "unistd.h")]
pub extern "C" fn tcsetpgrp(fd: c_int, pgrp: pid_t) -> c_int {
    let group = pgrp;
    c_result(raw::ioctl(fd as u32, 0x5410, &group as *const i32 as u64)) as c_int
}

#[c_api(header = "termios.h")]
pub extern "C" fn tcgetsid(fd: c_int) -> pid_t {
    let mut sid = 0i32;
    let rc = raw::ioctl(fd as u32, 0x5429, &mut sid as *mut i32 as u64);
    if rc < 0 {
        set_errno(Errno((-rc) as i32));
        return -1;
    }
    sid
}

#[c_api(header = "termios.h")]
pub unsafe extern "C" fn cfmakeraw(attributes: *mut CTermios) {
    if attributes.is_null() {
        return;
    }
    unsafe {
        // Linux cfmakeraw(3) bitmasks
        (*attributes).c_iflag &= !(0o1 | 0o2 | 0o10 | 0o40 | 0o100 | 0o200 | 0o400 | 0o2000);
        (*attributes).c_oflag &= !0o1;
        (*attributes).c_lflag &= !(0o10 | 0o100 | 0o2 | 0o1 | 0o100000);
        (*attributes).c_cflag &= !(0o60 | 0o400);
        (*attributes).c_cflag |= 0o60;
        (*attributes).c_cc[6] = 1; // VMIN
        (*attributes).c_cc[5] = 0; // VTIME
    }
}

#[c_api(header = "unistd.h")]
pub extern "C" fn getdtablesize() -> c_int {
    256 // Matches the kernel descriptor table limit.
}

#[c_api(header = "unistd.h")]
#[cfg_attr(feature = "c-sdk", linkage = "weak")]
pub static mut optarg: *mut c_char = ptr::null_mut();
#[c_api(header = "unistd.h")]
#[cfg_attr(feature = "c-sdk", linkage = "weak")]
pub static mut optind: c_int = 1;
#[c_api(header = "unistd.h")]
#[cfg_attr(feature = "c-sdk", linkage = "weak")]
pub static mut opterr: c_int = 1;
#[c_api(header = "unistd.h")]
#[cfg_attr(feature = "c-sdk", linkage = "weak")]
pub static mut optopt: c_int = 0;

static mut OPTION_OFFSET: usize = 1;

/// Parse POSIX short options without rearranging the argument vector.
#[c_api(header = "unistd.h")]
#[cfg_attr(feature = "c-sdk", linkage = "weak")]
pub unsafe extern "C" fn getopt(
    argc: c_int,
    argv: *const *mut c_char,
    options: *const c_char,
) -> c_int {
    unsafe {
        optarg = ptr::null_mut();
        if optind < 1 {
            optind = 1;
            OPTION_OFFSET = 1;
        }
        if optind >= argc {
            return -1;
        }
        let argument = *argv.add(optind as usize);
        let bytes = c_bytes(argument);
        if bytes.len() < 2 || bytes[0] != b'-' {
            return -1;
        }
        if OPTION_OFFSET == 1 && bytes == b"--" {
            optind += 1;
            return -1;
        }

        let index = OPTION_OFFSET.min(bytes.len() - 1);
        let option = bytes[index];
        let flags = c_bytes(options);
        let quiet = flags.first() == Some(&b':');
        let spec = flags
            .iter()
            .position(|&flag| flag == option && flag != b':');
        let takes_argument = spec.is_some_and(|offset| flags.get(offset + 1) == Some(&b':'));

        if takes_argument {
            optind += 1;
            OPTION_OFFSET = 1;
            if index + 1 < bytes.len() {
                optarg = argument.add(index + 1);
            } else if optind < argc {
                optarg = *argv.add(optind as usize);
                optind += 1;
            }
            if !optarg.is_null() {
                return c_int::from(option);
            }
        } else {
            OPTION_OFFSET = index + 1;
            if OPTION_OFFSET == bytes.len() {
                optind += 1;
                OPTION_OFFSET = 1;
            }
            if spec.is_some() {
                return c_int::from(option);
            }
        }

        optopt = c_int::from(option);
        if opterr != 0 && !quiet {
            let message = if takes_argument {
                c"option requires an argument"
            } else {
                c"unknown option"
            };
            crate::c_printf::fprintf(
                crate::c_stdio::stderr,
                c"%s -- %c\n".as_ptr(),
                message.as_ptr(),
                c_int::from(option),
            );
        }
        if takes_argument && quiet {
            c_int::from(b':')
        } else {
            c_int::from(b'?')
        }
    }
}

// --- SAEOS_1.8: privilege management, shadow auth, syslog, and BSD err(3) ---

#[c_api(header = "grp.h")]
pub unsafe extern "C" fn setgroups(size: usize, list: *const gid_t) -> c_int {
    c_result(unsafe { raw::syscall3(nr::SETGROUPS, size as u64, list as u64, 0) }) as c_int
}

#[c_api(header = "grp.h")]
pub unsafe extern "C" fn initgroups(user: *const c_char, group: gid_t) -> c_int {
    if user.is_null() {
        set_errno(Errno::EINVAL);
        return -1;
    }
    let Ok(username) = core::str::from_utf8(unsafe { c_bytes(user) }) else {
        set_errno(Errno::EINVAL);
        return -1;
    };
    let mut gids = Vec::new();
    gids.push(group);
    if let Ok(accounts) = crate::accounts::Accounts::load() {
        if let Some(account) = accounts.user(username) {
            for gid in accounts.supplementary_groups(account) {
                if !gids.contains(&gid) {
                    gids.push(gid);
                }
            }
        }
    }
    unsafe { setgroups(gids.len(), gids.as_ptr()) }
}

#[c_api(header = "unistd.h")]
pub extern "C" fn setresuid(ruid: uid_t, euid: uid_t, suid: uid_t) -> c_int {
    let unchanged = uid_t::MAX;
    let cur_r = getuid();
    let cur_e = geteuid();
    let target_r = if ruid == unchanged { cur_r } else { ruid };
    let target_e = if euid == unchanged { cur_e } else { euid };
    let target_s = if suid == unchanged { target_e } else { suid };
    if target_r == target_e && target_e == target_s {
        return setuid(target_e);
    }
    if target_r == cur_r && target_s == target_e {
        return setuid(target_e);
    }
    set_errno(Errno::ENOSYS);
    -1
}

#[c_api(header = "unistd.h")]
pub extern "C" fn setresgid(rgid: gid_t, egid: gid_t, sgid: gid_t) -> c_int {
    let unchanged = gid_t::MAX;
    let cur_r = getgid();
    let cur_e = getegid();
    let target_r = if rgid == unchanged { cur_r } else { rgid };
    let target_e = if egid == unchanged { cur_e } else { egid };
    let target_s = if sgid == unchanged { target_e } else { sgid };
    if target_r == target_e && target_e == target_s {
        return setgid(target_e);
    }
    if target_r == cur_r && target_s == target_e {
        return setgid(target_e);
    }
    set_errno(Errno::ENOSYS);
    -1
}

/// Verify `user` and `password` against `/etc/shadow` using SaeOS's Argon2id verifier.
/// Returns 0 on authentication success, -1 on failure.
#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn saeos_verify_shadow(
    user: *const c_char,
    password_ptr: *const c_char,
) -> c_int {
    if user.is_null() || password_ptr.is_null() {
        set_errno(Errno::EINVAL);
        return -1;
    }
    let Ok(username) = core::str::from_utf8(unsafe { c_bytes(user) }) else {
        set_errno(Errno::EINVAL);
        return -1;
    };
    let secret = unsafe { c_bytes(password_ptr) };

    let Ok(mut file) = crate::io::File::open("/etc/shadow") else {
        set_errno(Errno::EACCES);
        return -1;
    };
    let Ok(meta) = crate::fs::metadata_fd(file.fd()) else {
        set_errno(Errno::EACCES);
        return -1;
    };
    if meta.file_type != crate::fs::FileType::File
        || meta.uid != 0
        || meta.gid != 0
        || meta.mode != 0o600
    {
        set_errno(Errno::EPERM);
        return -1;
    }
    let mut raw_records = Vec::new();
    if file.read_to_end(&mut raw_records).is_err() {
        set_errno(Errno::EIO);
        return -1;
    }
    let Ok(shadow) = alloc::string::String::from_utf8(raw_records) else {
        set_errno(Errno::EINVAL);
        return -1;
    };
    let record = crate::password::shadow_record(&shadow, username);
    if crate::password::verify(record, secret) {
        0
    } else {
        set_errno(Errno::EACCES);
        -1
    }
}

#[c_api(header = "syslog.h")]
pub unsafe extern "C" fn openlog(_ident: *const c_char, _option: c_int, _facility: c_int) {}

#[c_api(header = "syslog.h")]
pub unsafe extern "C" fn syslog(_priority: c_int, _format: *const c_char, _args: ...) {}

#[c_api(header = "syslog.h")]
pub extern "C" fn closelog() {}

unsafe fn print_err_prefix(fmt: *const c_char, args: core::ffi::VaList<'_>, with_errno: bool) {
    let saved_errno = errno();
    let prog = crate::env::args().next().unwrap_or("saeos");
    let prog_base = prog.rsplit('/').next().unwrap_or(prog);
    let stderr = unsafe { crate::c_stdio::stderr };
    let mut name_buf = Vec::with_capacity(prog_base.len() + 1);
    name_buf.extend_from_slice(prog_base.as_bytes());
    name_buf.push(0);
    unsafe {
        crate::c_printf::fprintf(stderr, c"%s: ".as_ptr(), name_buf.as_ptr());
        if !fmt.is_null() {
            crate::c_printf::vfprintf(stderr, fmt, args);
            if with_errno {
                crate::c_printf::fprintf(stderr, c": ".as_ptr());
            }
        }
        if with_errno {
            let msg = crate::c_std::strerror(saved_errno.0);
            crate::c_printf::fprintf(stderr, c"%s".as_ptr(), msg);
        }
        crate::c_printf::fprintf(stderr, c"\n".as_ptr());
        crate::c_stdio::fflush(stderr);
    }
}

#[c_api(header = "err.h")]
pub unsafe extern "C" fn vwarn(fmt: *const c_char, args: core::ffi::VaList<'_>) {
    unsafe { print_err_prefix(fmt, args, true) };
}

#[c_api(header = "err.h")]
pub unsafe extern "C" fn vwarnx(fmt: *const c_char, args: core::ffi::VaList<'_>) {
    unsafe { print_err_prefix(fmt, args, false) };
}

#[c_api(header = "err.h")]
pub unsafe extern "C" fn warn(fmt: *const c_char, args: ...) {
    unsafe { vwarn(fmt, args) };
}

#[c_api(header = "err.h")]
pub unsafe extern "C" fn warnx(fmt: *const c_char, args: ...) {
    unsafe { vwarnx(fmt, args) };
}

#[c_api(header = "err.h")]
pub unsafe extern "C" fn verr(eval: c_int, fmt: *const c_char, args: core::ffi::VaList<'_>) -> ! {
    unsafe { vwarn(fmt, args) };
    crate::process::exit(eval);
}

#[c_api(header = "err.h")]
pub unsafe extern "C" fn verrx(eval: c_int, fmt: *const c_char, args: core::ffi::VaList<'_>) -> ! {
    unsafe { vwarnx(fmt, args) };
    crate::process::exit(eval);
}

#[c_api(header = "err.h")]
pub unsafe extern "C" fn err(eval: c_int, fmt: *const c_char, args: ...) -> ! {
    unsafe { verr(eval, fmt, args) }
}

#[c_api(header = "err.h")]
pub unsafe extern "C" fn errx(eval: c_int, fmt: *const c_char, args: ...) -> ! {
    unsafe { verrx(eval, fmt, args) }
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn posix_openpt(flags: c_int) -> c_int {
    const O_NOCTTY: c_int = 0o400;
    if flags & 3 != raw::O_RDWR as c_int {
        set_errno(Errno::EINVAL);
        return -1;
    }
    // Opening ptmx never acquires a controlling terminal.
    let extra = flags & !(O_NOCTTY | 3);
    if extra & !(crate::c_types::O_NONBLOCK | raw::O_CLOEXEC as c_int) != 0 {
        set_errno(Errno::EINVAL);
        return -1;
    }
    c_result(raw::open(b"/dev/ptmx\0", flags as u64 & !(O_NOCTTY as u64))) as c_int
}

// SaeOS assigns the calling user's credentials and mode 0600 at allocation.
// TIOCGPTN also works on slaves for ttyname, so validate the master separately.
fn check_master(fd: c_int) -> crate::errno::Result<()> {
    let mut locked = 0i32;
    crate::errno::check(raw::ioctl(
        fd as u32,
        0x8004_5439,
        (&mut locked as *mut i32) as u64,
    ))?;
    Ok(())
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn grantpt(fd: c_int) -> c_int {
    if let Err(error) = check_master(fd) {
        set_errno(error);
        return -1;
    }
    0
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn unlockpt(fd: c_int) -> c_int {
    if let Err(error) = crate::tty::unlock_pty_slave(fd as u32) {
        set_errno(error);
        return -1;
    }
    0
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn ptsname_r(fd: c_int, buf: *mut c_char, len: usize) -> c_int {
    let number = match check_master(fd).and_then(|_| crate::tty::pty_number(fd as u32)) {
        Ok(number) => number,
        Err(error) => return error.0,
    };
    let name = alloc::format!("/dev/pts/{number}\0");
    if buf.is_null() {
        return Errno::EINVAL.0;
    }
    if len < name.len() {
        return Errno::ERANGE.0;
    }
    unsafe { ptr::copy_nonoverlapping(name.as_ptr().cast(), buf, name.len()) };
    0
}

#[thread_local]
static mut PTY_NAME: [c_char; 32] = [0; 32];

#[c_api(header = "stdlib.h")]
pub extern "C" fn ptsname(fd: c_int) -> *mut c_char {
    let buf = ptr::addr_of_mut!(PTY_NAME).cast();
    let code = unsafe { ptsname_r(fd, buf, 32) };
    if code != 0 {
        set_errno(Errno(code));
        return ptr::null_mut();
    }
    buf
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn pipe2(fds: *mut c_int, flags: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::PIPE2, fds as u64, flags as u64, 0) }) as c_int
}
