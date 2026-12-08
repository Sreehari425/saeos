//! C process, descriptor, and signal interfaces.

#![allow(clippy::missing_safety_doc)]

use crate::c::{c_bytes, c_result, environ, getenv};
use crate::c_fs::Timespec;
use crate::errno::{Errno, errno, set_errno};
use crate::raw::{self, nr};
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

#[unsafe(no_mangle)]
pub extern "C" fn fork() -> c_int {
    c_result(raw::fork()) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            nr::WAIT4,
            [pid as u64, status as u64, options as u64, 0, 0, 0],
        )
    }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wait(status: *mut c_int) -> c_int {
    unsafe { waitpid(-1, status, 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn execve(
    path: *const c_char,
    argv: *const *mut c_char,
    envp: *const *mut c_char,
) -> c_int {
    c_result(unsafe { raw::syscall3(nr::EXECVE, path as u64, argv as u64, envp as u64) }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn execv(path: *const c_char, argv: *const *mut c_char) -> c_int {
    unsafe { execve(path, argv, environ) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn execvp(name: *const c_char, argv: *const *mut c_char) -> c_int {
    let name_bytes = unsafe { c_bytes(name) };
    if name_bytes.contains(&b'/') {
        return unsafe { execv(name, argv) };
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
        unsafe { execv(path.as_ptr().cast(), argv) };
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

#[unsafe(no_mangle)]
pub extern "C" fn getpid() -> c_int {
    raw::getpid() as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn getppid() -> c_int {
    raw::getppid() as c_int
}

macro_rules! identity {
    ($name:ident, $number:ident) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn $name() -> u32 {
            unsafe { raw::syscall3(nr::$number, 0, 0, 0) as u32 }
        }
    };
}
identity!(getuid, GETUID);
identity!(geteuid, GETEUID);
identity!(getgid, GETGID);
identity!(getegid, GETEGID);

#[unsafe(no_mangle)]
pub extern "C" fn dup(fd: c_int) -> c_int {
    c_result(raw::dup(fd as u32)) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn dup2(fd: c_int, target: c_int) -> c_int {
    c_result(raw::dup2(fd as u32, target as u32)) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pipe(fds: *mut c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::PIPE2, fds as u64, 0, 0) }) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn __saeos_fcntl(fd: c_int, command: c_int, value: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::FCNTL, fd as u64, command as u64, value as u64) }) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn isatty(fd: c_int) -> c_int {
    let mut size = [0u16; 4];
    (c_result(raw::ioctl(
        fd as u32,
        raw::TIOCGWINSZ,
        size.as_mut_ptr() as u64,
    )) >= 0)
        .into()
}

#[repr(C)]
pub struct Sigaction {
    handler: usize,
    mask: u64,
    flags: c_int,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigaction(
    signal: c_int,
    desired: *const Sigaction,
    previous: *mut Sigaction,
) -> c_int {
    const SA_RESTORER: u64 = 0x0400_0000;
    let kernel_action = if desired.is_null() {
        [0; 4]
    } else {
        let desired = unsafe { &*desired };
        [
            desired.handler as u64,
            desired.flags as u32 as u64 | SA_RESTORER,
            crate::signal::saeos_sigreturn as *const () as u64,
            desired.mask,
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
                handler: old[0] as usize,
                flags: (old[1] & !SA_RESTORER) as c_int,
                mask: old[3],
            });
        }
    }
    result
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigprocmask(how: c_int, desired: *const u64, previous: *mut u64) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            nr::RT_SIGPROCMASK,
            [how as u64, desired as u64, previous as u64, 8, 0, 0],
        )
    }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigemptyset(set: *mut u64) -> c_int {
    unsafe { set.write(0) };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigfillset(set: *mut u64) -> c_int {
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigaddset(set: *mut u64, signal: c_int) -> c_int {
    let Some(bit) = signal_bit(signal) else {
        return -1;
    };
    unsafe { *set |= bit };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigdelset(set: *mut u64, signal: c_int) -> c_int {
    let Some(bit) = signal_bit(signal) else {
        return -1;
    };
    unsafe { *set &= !bit };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigismember(set: *const u64, signal: c_int) -> c_int {
    let Some(bit) = signal_bit(signal) else {
        return -1;
    };
    (unsafe { set.read() } & bit != 0).into()
}

#[unsafe(no_mangle)]
pub extern "C" fn signal(signal: c_int, handler: usize) -> usize {
    let desired = Sigaction {
        handler,
        flags: 0x1000_0000,
        mask: 0,
    };
    let mut previous = Sigaction {
        handler: 0,
        flags: 0,
        mask: 0,
    };
    if unsafe { sigaction(signal, &desired, &mut previous) } < 0 {
        usize::MAX
    } else {
        previous.handler
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kill(pid: c_int, signal: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(nr::KILL, pid as u64, signal as u64, 0) }) as c_int
}

#[unsafe(no_mangle)]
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
        _ => c"Unknown signal",
    };
    text.as_ptr().cast_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pselect(
    count: c_int,
    read: *mut c_void,
    write: *mut c_void,
    except: *mut c_void,
    timeout: *const Timespec,
    mask: *const u64,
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

#[repr(C)]
pub struct Passwd {
    name: *mut c_char,
    password: *mut c_char,
    uid: u32,
    gid: u32,
    gecos: *mut c_char,
    home: *mut c_char,
    shell: *mut c_char,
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
    let [name, password, gecos, home, shell] = pointers;
    let account = &raw mut ACCOUNT;
    unsafe {
        *account = Some(AccountBuffer {
            record: Passwd {
                name,
                password,
                uid: entry.uid,
                gid: entry.gid,
                gecos,
                home,
                shell,
            },
            strings,
        });
        let storage = (*account).as_mut().unwrap();
        // Own the backing memory for the lifetime of this thread-local record.
        debug_assert!(!storage.strings.is_empty());
        &mut storage.record
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpwnam(name: *const c_char) -> *mut Passwd {
    let Ok(name) = core::str::from_utf8(unsafe { c_bytes(name) }) else {
        return ptr::null_mut();
    };
    passwd(|accounts| accounts.user(name))
}

#[unsafe(no_mangle)]
pub extern "C" fn getpwuid(uid: u32) -> *mut Passwd {
    passwd(|accounts| accounts.user_by_id(uid))
}

#[unsafe(no_mangle)]
pub extern "C" fn getlogin() -> *mut c_char {
    let account = getpwuid(getuid());
    if account.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*account).name }
    }
}
