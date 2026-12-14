//! Processes: fork, exec, wait, exit, and the current directory.

use crate::errno::{Errno, Result, check};
use crate::io::c_path;
use crate::raw;
use alloc::string::String;
use alloc::vec::Vec;

pub enum Fork {
    /// In the new process.
    Child,
    /// In the original process, with the child's pid.
    Parent(u64),
}

pub fn fork() -> Result<Fork> {
    match check(raw::fork())? {
        0 => Ok(Fork::Child),
        pid => Ok(Fork::Parent(pid)),
    }
}

/// NUL-terminated copies of `strings` and a NULL-terminated pointer array.
fn c_strings(strings: &[&str]) -> Result<(Vec<Vec<u8>>, Vec<*const u8>)> {
    let owned = strings
        .iter()
        .map(|string| c_path(string))
        .collect::<Result<Vec<_>>>()?;
    let mut pointers: Vec<*const u8> = owned.iter().map(|string| string.as_ptr()).collect();
    pointers.push(core::ptr::null());
    Ok((owned, pointers))
}

fn execve(path: &str, args: &[&str], environment: *const *const u8) -> Errno {
    let result = (|| {
        let path = c_path(path)?;
        let (_strings, argv) = c_strings(args)?;
        check(unsafe {
            raw::syscall3(
                raw::nr::EXECVE,
                path.as_ptr() as u64,
                argv.as_ptr() as u64,
                environment as u64,
            )
        })
    })();
    match result {
        Err(error) => error,
        Ok(_) => Errno::EINVAL,
    }
}

/// Replace this program with `path`, run with `args` (`args[0]` is its
/// name) and `environment` (`NAME=value`). Only returns on failure.
pub fn exec(path: &str, args: &[&str], environment: &[&str]) -> Errno {
    match c_strings(environment) {
        Ok((_strings, envp)) => execve(path, args, envp.as_ptr()),
        Err(error) => error,
    }
}

/// [`exec`] with this program's own environment.
pub fn exec_inherit(path: &str, args: &[&str]) -> Errno {
    execve(path, args, crate::env::raw_environment())
}

pub const WNOHANG: u64 = raw::WNOHANG;
pub const WUNTRACED: u64 = 2;
pub const WCONTINUED: u64 = 8;

/// How a child ended or changed job-control state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitStatus(pub i32);

impl ExitStatus {
    /// The exit code, if it exited normally.
    pub fn code(self) -> Option<i32> {
        raw::exited_with(self.0)
    }

    /// The signal that killed it, if any.
    pub fn signal(self) -> Option<i32> {
        if self.stopped().is_some() || self.continued() {
            return None;
        }
        raw::killed_by(self.0)
    }

    /// The signal that stopped it (`WIFSTOPPED`), if any.
    pub fn stopped(self) -> Option<i32> {
        ((self.0 & 0xff) == 0x7f).then_some((self.0 >> 8) & 0xff)
    }

    /// Whether the child was resumed by `SIGCONT` (`WIFCONTINUED`).
    pub fn continued(self) -> bool {
        self.0 == 0xffff
    }

    pub fn success(self) -> bool {
        self.code() == Some(0)
    }
}

/// Send `signal` to process `pid` (or process group `-pgid` when negative).
pub fn kill(pid: i64, signal: i32) -> Result<()> {
    check(unsafe { raw::syscall3(raw::nr::KILL, pid as u64, signal as u64, 0) }).map(|_| ())
}

/// End a direct child without letting it mask or catch the signal.
pub fn terminate_child(pid: u64) -> Result<()> {
    check(unsafe { raw::syscall3(raw::nr::KILL, pid, 9, 0) }).map(|_| ())
}

/// Wait for `pid` (or any child) to end.
pub fn wait(pid: Option<u64>) -> Result<(u64, ExitStatus)> {
    let mut status = 0;
    let target = pid.map_or(-1, |pid| pid as i64);
    let child = check(raw::wait4(target, &mut status, 0))?;
    Ok((child, ExitStatus(status)))
}

/// Wait with explicit `wait4` target and options (`WNOHANG | WUNTRACED | WCONTINUED`).
pub fn wait_options(target: i64, options: u64) -> Result<Option<(u64, ExitStatus)>> {
    let mut status = 0;
    match check(raw::wait4(target, &mut status, options))? {
        0 => Ok(None),
        child => Ok(Some((child, ExitStatus(status)))),
    }
}

/// Like [`wait`], but `None` if no such child has ended yet.
pub fn try_wait(pid: Option<u64>) -> Result<Option<(u64, ExitStatus)>> {
    let mut status = 0;
    let target = pid.map_or(-1, |pid| pid as i64);
    match check(raw::wait4(target, &mut status, raw::WNOHANG))? {
        0 => Ok(None),
        child => Ok(Some((child, ExitStatus(status)))),
    }
}

/// End the program: flush stdout, then exit with `code`.
pub fn exit(code: i32) -> ! {
    #[cfg(feature = "c-runtime")]
    {
        crate::c_pthread::cleanup();
        #[cfg(feature = "shared-libc")]
        crate::dynamic::cleanup();
        crate::c_std::run_exit_handlers();
        #[cfg(feature = "shared-libc")]
        (crate::dynamic::api().fini)();
        unsafe { crate::c_stdio::fflush(core::ptr::null_mut()) };
    }
    crate::io::flush();
    raw::exit_now(code)
}

pub fn id() -> u64 {
    raw::getpid() as u64
}

pub fn parent_id() -> u64 {
    raw::getppid() as u64
}

/// Create a new session and become its group and session leader.
pub fn setsid() -> Result<i32> {
    check(unsafe { raw::syscall3(raw::nr::SETSID, 0, 0, 0) }).map(|sid| sid as i32)
}

/// Return the session ID. PID zero means the calling process.
pub fn getsid(pid: i32) -> Result<i32> {
    check(unsafe { raw::syscall3(raw::nr::GETSID, pid as u64, 0, 0) }).map(|sid| sid as i32)
}

/// Return the process group ID. PID zero means the calling process.
pub fn getpgid(pid: i32) -> Result<i32> {
    check(unsafe { raw::syscall3(raw::nr::GETPGID, pid as u64, 0, 0) }).map(|pgid| pgid as i32)
}

pub fn setpgid(pid: i32, pgid: i32) -> Result<()> {
    check(unsafe { raw::syscall3(raw::nr::SETPGID, pid as u64, pgid as u64, 0) }).map(|_| ())
}

/// Select the default SIGINT action or ignore it. The disposition is inherited.
pub fn ignore_sigint(ignore: bool) -> Result<()> {
    use crate::signal::{self, Disposition, SIGINT, SignalSet};
    let disposition = if ignore {
        Disposition::Ignore
    } else {
        Disposition::Default
    };
    signal::set_action(SIGINT, disposition, SignalSet::EMPTY)
}

pub fn uid() -> u32 {
    unsafe { raw::syscall3(raw::nr::GETUID, 0, 0, 0) as u32 }
}

pub fn effective_uid() -> u32 {
    unsafe { raw::syscall3(raw::nr::GETEUID, 0, 0, 0) as u32 }
}

pub fn gid() -> u32 {
    unsafe { raw::syscall3(raw::nr::GETGID, 0, 0, 0) as u32 }
}

pub fn effective_gid() -> u32 {
    unsafe { raw::syscall3(raw::nr::GETEGID, 0, 0, 0) as u32 }
}

pub fn groups() -> Result<Vec<u32>> {
    let count = check(unsafe { raw::syscall3(raw::nr::GETGROUPS, 0, 0, 0) })?;
    let mut groups = alloc::vec![0u32; count as usize];
    let count =
        check(unsafe { raw::syscall3(raw::nr::GETGROUPS, count, groups.as_mut_ptr() as u64, 0) })?;
    groups.truncate(count as usize);
    Ok(groups)
}

pub fn set_uid(uid: u32) -> Result<()> {
    check(unsafe { raw::syscall3(raw::nr::SETUID, uid.into(), 0, 0) }).map(|_| ())
}

pub fn set_gid(gid: u32) -> Result<()> {
    check(unsafe { raw::syscall3(raw::nr::SETGID, gid.into(), 0, 0) }).map(|_| ())
}

pub fn set_groups(groups: &[u32]) -> Result<()> {
    check(unsafe {
        raw::syscall3(
            raw::nr::SETGROUPS,
            groups.len() as u64,
            groups.as_ptr() as u64,
            0,
        )
    })
    .map(|_| ())
}

pub fn set_current_dir(path: &str) -> Result<()> {
    check(raw::chdir(&c_path(path)?)).map(|_| ())
}

pub fn current_dir() -> Result<String> {
    let mut buffer = [0u8; 4096];
    let length = check(raw::getcwd(&mut buffer))? as usize;
    Ok(String::from_utf8_lossy(&buffer[..length.saturating_sub(1)]).into_owned())
}
