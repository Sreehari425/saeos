//! System calls, with Linux x86_64 numbers and calling convention:
//!
//! ```text
//! rax = number, args in rdi rsi rdx r10 r8 r9
//! result in rax: >= 0 on success, -errno on failure
//! ```
//!
//! [`dispatch`] is the whole table. It reaches user memory only through a
//! [`UserMemory`] and the process only through [`ProcessOps`], so the host
//! model runs it against a fake address space, and the kernel against the
//! current process. The `SYSCALL` instruction entry (later, with ring 3)
//! only has to call [`dispatch_current`]; until then kernel tasks call it
//! directly.

pub mod abi;
pub mod memory;
#[cfg(all(feature = "net", not(host_model)))]
mod net;
pub mod numbers;
pub mod time;

use crate::fs::credentials::{CredentialChange, Credentials, MAX_GROUPS};
use crate::fs::vfs::Vfs;
use crate::fs::{Errno, FileTable};
use crate::process::Job;
use crate::task::ProcessId;
use alloc::string::String;
// The model includes `uaccess.rs` at the crate root rather than under `mm`.
#[cfg(not(host_model))]
use crate::mm::uaccess::{UserMemory, check_range};
#[cfg(not(host_model))]
use crate::mm::vma::Protection;
#[cfg(host_model)]
use crate::uaccess::{UserMemory, check_range};
#[cfg(host_model)]
use crate::vma::Protection;
use alloc::vec::Vec;

/// Longest path accepted, including the NUL (Linux's `PATH_MAX`).
pub const PATH_MAX: usize = 4096;

/// Largest single read or write; longer requests are short transfers, as
/// POSIX allows.
const MAX_TRANSFER: usize = 64 * 1024;

/// What the process side of the kernel provides to syscalls.
pub trait ProcessOps {
    fn getpid(&self) -> u64;
    fn getppid(&self) -> u64;
    fn job(&self, pid: i32) -> Result<Job, Errno>;
    fn create_session(&self) -> Result<u64, Errno>;
    fn set_group(&self, pid: i32, pgid: i32) -> Result<(), Errno>;
    fn has_group(&self, job: Job) -> bool;
    fn ignores_sigint(&self) -> bool;
    fn ignore_sigint(&self, ignore: bool);
    fn credentials(&self) -> Credentials;
    fn change_credentials(&self, change: CredentialChange) -> Result<(), Errno>;
    /// Wait for a child (`None`: any child) to exit; returns its pid and
    /// exit status, or `None` with `no_hang` when none has exited yet.
    fn wait(&self, pid: Option<u64>, no_hang: bool) -> Result<Option<(u64, i32)>, Errno>;
    /// `fork`: the child's pid (the child itself sees 0).
    fn fork(&self) -> Result<u64, Errno>;
    /// Replace the program; on success the syscall returns into the new
    /// one. On failure the caller's program is untouched.
    fn execve(&self, path: &str, argv: &[&str], envp: &[&str]) -> Result<(), Errno>;
    /// The current directory (absolute, normalised).
    fn cwd(&self) -> String;
    fn set_cwd(&self, path: String);
    /// Move the program break; returns the new break, or the old one if it
    /// could not move.
    fn brk(&self, address: u64) -> u64;
    /// Map anonymous private memory; returns its address.
    fn mmap(
        &self,
        hint: u64,
        length: u64,
        protection: Protection,
        fixed: bool,
    ) -> Result<u64, Errno>;
    /// Map device memory at `physical` (page-aligned), shared; returns its
    /// address.
    fn mmap_device(
        &self,
        hint: u64,
        length: u64,
        protection: Protection,
        physical: u64,
        fixed: bool,
    ) -> Result<u64, Errno>;
    fn munmap(&self, start: u64, length: u64) -> Result<(), Errno>;
    fn mprotect(&self, start: u64, length: u64, protection: Protection) -> Result<(), Errno>;
    /// The calling thread's FS base (already validated as a user address).
    fn set_fs_base(&self, base: u64);
    fn fs_base(&self) -> u64;
    /// Nanoseconds since boot.
    fn monotonic_ns(&self) -> u64;
    /// Nanoseconds since the Unix epoch, if the wall-clock time is known.
    fn realtime_ns(&self) -> Option<u64>;
    /// Sleep until `monotonic_ns()` reaches `deadline` (at least that long).
    fn sleep_until_ns(&self, deadline: u64);
}

pub struct Context<'a, M: UserMemory> {
    pub memory: &'a M,
    pub vfs: &'a Vfs,
    pub files: &'a FileTable,
    pub process: &'a dyn ProcessOps,
}

/// The result of a syscall. `exit` does not return to the caller; the
/// caller (kernel glue) ends the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Return(i64),
    Exit(i32),
}

fn result(value: Result<u64, Errno>) -> Outcome {
    Outcome::Return(match value {
        Ok(value) => value as i64,
        Err(error) => -i64::from(error.code()),
    })
}

/// Run syscall `number` with `args`.
pub fn dispatch<M: UserMemory>(context: &Context<M>, number: u64, args: [u64; 6]) -> Outcome {
    use numbers::*;
    let [a0, a1, a2, a3, a4, a5] = args;
    let value = match number {
        READ => read(context, a0, a1, a2),
        WRITE => write(context, a0, a1, a2),
        OPEN => open(context, a0, a1, a2 as u16),
        CLOSE => fd(a0).and_then(|fd| context.vfs.close(context.files, fd).map(|()| 0)),
        CLOSE_RANGE if a2 == 0 => context.files.close_range(a0 as u32, a1 as u32).map(|()| 0),
        CLOSE_RANGE => Err(Errno::EINVAL),
        STAT => stat(context, a0, a1),
        FSTAT => fd(a0).and_then(|fd| {
            let stat = context.vfs.fstat(context.files, fd)?;
            context.memory.write(a1, &abi::encode_stat(&stat))?;
            Ok(0)
        }),
        LSEEK => lseek(context, a0, a1, a2),
        MMAP => memory::mmap(context, a0, a1, a2, a3, a4, a5),
        MPROTECT => memory::mprotect(context.process, a0, a1, a2),
        MUNMAP => memory::munmap(context.process, a0, a1),
        BRK => Ok(memory::brk(context.process, a0)),
        RT_SIGACTION => sigaction(context, a0 as i32, a1, a2, a3),
        IOCTL => ioctl(context, a0, a1, a2),
        ARCH_PRCTL => memory::arch_prctl(context, a0, a1),
        #[cfg(all(feature = "net", not(host_model)))]
        SOCKET => net::socket(context, a0, a1, a2),
        #[cfg(all(feature = "net", not(host_model)))]
        BIND => net::bind(context, a0, a1, a2),
        #[cfg(all(feature = "net", not(host_model)))]
        SENDTO => net::sendto(context, args),
        #[cfg(all(feature = "net", not(host_model)))]
        RECVFROM => net::recvfrom(context, args),
        #[cfg(all(feature = "net", not(host_model)))]
        CONNECT => net::connect(context, a0, a1, a2),
        #[cfg(all(feature = "net", not(host_model)))]
        LISTEN => net::listen(context, a0, a1),
        #[cfg(all(feature = "net", not(host_model)))]
        ACCEPT => net::accept(context, a0, a1, a2, 0),
        #[cfg(all(feature = "net", not(host_model)))]
        ACCEPT4 => net::accept(context, a0, a1, a2, a3),
        #[cfg(all(feature = "net", not(host_model)))]
        SHUTDOWN => net::shutdown(context, a0, a1),
        GETPID => Ok(context.process.getpid()),
        GETPPID => Ok(context.process.getppid()),
        GETSID => context.process.job(a0 as i32).map(|job| job.session.0),
        GETPGID => context.process.job(a0 as i32).map(|job| job.group.0),
        SETSID => context.process.create_session(),
        SETPGID => context.process.set_group(a0 as i32, a1 as i32).map(|()| 0),
        GETUID | GETEUID => Ok(u64::from(context.process.credentials().uid)),
        GETGID | GETEGID => Ok(u64::from(context.process.credentials().gid)),
        SETUID => change_id(context, a0 as u32, CredentialChange::Uid),
        SETGID => change_id(context, a0 as u32, CredentialChange::Gid),
        GETGROUPS => getgroups(context, a0 as i32, a1),
        SETGROUPS => setgroups(context, a0, a1),
        DUP => fd(a0).and_then(|fd| context.files.dup(fd).map(u64::from)),
        DUP2 => fd(a0)
            .and_then(|old| Ok((old, fd(a1)?)))
            .and_then(|(old, new)| context.files.dup2(old, new).map(u64::from)),
        FORK => context.process.fork(),
        EXECVE => execve(context, a0, a1, a2),
        GETCWD => getcwd(context, a0, a1),
        CHDIR => chdir(context, a0),
        EXIT | EXIT_GROUP => return Outcome::Exit((a0 & 0xff) as i32),
        WAIT4 => wait4(context, a0, a1, a2, a3),
        RENAME => path(context, a0)
            .and_then(|old| Ok((old, path(context, a1)?)))
            .and_then(|(old, new)| {
                context
                    .vfs
                    .rename_as(&old, &new, &context.process.credentials())
                    .map(|()| 0)
            }),
        MKDIR => path(context, a0).and_then(|path| {
            context
                .vfs
                .mkdir_as(&path, a1 as u16, &context.process.credentials())
                .map(|()| 0)
        }),
        RMDIR => path(context, a0).and_then(|path| {
            context
                .vfs
                .rmdir_as(&path, &context.process.credentials())
                .map(|()| 0)
        }),
        UNLINK => path(context, a0).and_then(|path| {
            context
                .vfs
                .unlink_as(&path, &context.process.credentials())
                .map(|()| 0)
        }),
        CHMOD => path(context, a0).and_then(|path| {
            context
                .vfs
                .chmod(&path, a1 as u16, &context.process.credentials())
                .map(|()| 0)
        }),
        CHOWN => path(context, a0).and_then(|path| {
            let id = |raw: u64| (raw as u32 != u32::MAX).then_some(raw as u32);
            context
                .vfs
                .chown(&path, id(a1), id(a2), &context.process.credentials())
                .map(|()| 0)
        }),
        GETDENTS64 => getdents64(context, a0, a1, a2),
        NANOSLEEP => time::nanosleep(context, a0),
        CLOCK_GETTIME => time::clock_gettime(context, a0, a1),
        CLOCK_NANOSLEEP => time::clock_nanosleep(context, a0, a1, a2),
        _ => Err(Errno::ENOSYS),
    };
    result(value)
}

fn change_id<M: UserMemory>(
    context: &Context<M>,
    id: u32,
    change: fn(u32) -> CredentialChange,
) -> Result<u64, Errno> {
    if id == u32::MAX {
        return Err(Errno::EINVAL);
    }
    context.process.change_credentials(change(id)).map(|()| 0)
}

fn getgroups<M: UserMemory>(context: &Context<M>, size: i32, list: u64) -> Result<u64, Errno> {
    let groups = context.process.credentials().groups;
    if size != 0 {
        if size < 0 || (size as usize) < groups.len() {
            return Err(Errno::EINVAL);
        }
        if !groups.is_empty() {
            let bytes: Vec<_> = groups.iter().flat_map(|gid| gid.to_le_bytes()).collect();
            context.memory.write(list, &bytes)?;
        }
    }
    Ok(groups.len() as u64)
}

fn setgroups<M: UserMemory>(context: &Context<M>, size: u64, list: u64) -> Result<u64, Errno> {
    if context.process.credentials().uid != 0 {
        return Err(Errno::EPERM);
    }
    if size > MAX_GROUPS as u64 {
        return Err(Errno::EINVAL);
    }
    let mut bytes = alloc::vec![0; size as usize * 4];
    if !bytes.is_empty() {
        context.memory.read(list, &mut bytes)?;
    }
    let groups: Vec<_> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&gid| u32::from_le_bytes(gid))
        .collect();
    if groups.contains(&u32::MAX) {
        return Err(Errno::EINVAL);
    }
    context
        .process
        .change_credentials(CredentialChange::Groups(groups))
        .map(|()| 0)
}

fn fd(value: u64) -> Result<u32, Errno> {
    u32::try_from(value).map_err(|_| Errno::EBADF)
}

/// A path argument: NUL-terminated, at most `PATH_MAX`, not empty, and
/// resolved against the current directory.
fn path<M: UserMemory>(context: &Context<M>, address: u64) -> Result<String, Errno> {
    let path = context.memory.read_cstr(address, PATH_MAX - 1)?;
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    Ok(crate::fs::path::resolve(&context.process.cwd(), &path))
}

/// Most argv + envp entries `execve` accepts, and their total size (the
/// initial stack's argument area, as on Linux a quarter of the stack).
pub const MAX_ARGUMENTS: usize = 1024;
pub const MAX_ARGUMENT_BYTES: usize = 32 * 1024;

/// Read a NULL-terminated array of string pointers (`argv`, `envp`). A
/// NULL array is empty. `E2BIG` past the limits shared by both arrays.
pub fn read_string_array<M: UserMemory>(
    memory: &M,
    address: u64,
    budget: &mut usize,
) -> Result<Vec<String>, Errno> {
    let mut strings = Vec::new();
    if address == 0 {
        return Ok(strings);
    }
    for index in 0..=MAX_ARGUMENTS {
        if index == MAX_ARGUMENTS {
            return Err(Errno::E2BIG);
        }
        let mut pointer = [0u8; 8];
        memory.read(address + index as u64 * 8, &mut pointer)?;
        let pointer = u64::from_le_bytes(pointer);
        if pointer == 0 {
            break;
        }
        let string = memory
            .read_cstr(pointer, (*budget).min(PATH_MAX * 8))
            .map_err(|error| match error {
                Errno::ENAMETOOLONG => Errno::E2BIG,
                error => error,
            })?;
        *budget = budget.checked_sub(string.len() + 1).ok_or(Errno::E2BIG)?;
        strings.push(string);
    }
    Ok(strings)
}

fn execve<M: UserMemory>(
    context: &Context<M>,
    path_address: u64,
    argv: u64,
    envp: u64,
) -> Result<u64, Errno> {
    let path = path(context, path_address)?;
    let mut budget = MAX_ARGUMENT_BYTES;
    let argv = read_string_array(context.memory, argv, &mut budget)?;
    let envp = read_string_array(context.memory, envp, &mut budget)?;
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let envp: Vec<&str> = envp.iter().map(String::as_str).collect();
    context.process.execve(&path, &argv, &envp)?;
    Ok(0)
}

fn sigaction<M: UserMemory>(
    context: &Context<M>,
    signal: i32,
    action: u64,
    previous: u64,
    mask_size: u64,
) -> Result<u64, Errno> {
    if mask_size != 8 || !(1..=64).contains(&signal) {
        return Err(Errno::EINVAL);
    }
    if signal != 2 {
        return Err(Errno::EOPNOTSUPP);
    }
    // Linux x86-64 kernel sigaction: handler, flags, restorer, one mask word.
    let mut bytes = [0; 32];
    let ignore = if action == 0 {
        None
    } else {
        context.memory.read(action, &mut bytes)?;
        let handler = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        if handler > 1 || bytes[8..].iter().any(|&byte| byte != 0) {
            return Err(Errno::EOPNOTSUPP);
        }
        Some(handler == 1)
    };
    if previous != 0 {
        bytes.fill(0);
        bytes[0] = u8::from(context.process.ignores_sigint());
        context.memory.write(previous, &bytes)?;
    }
    if let Some(ignore) = ignore {
        context.process.ignore_sigint(ignore);
    }
    Ok(0)
}

/// `ioctl(fd, request, arg)`. On the console: the terminal queries a libc
/// needs (`isatty` uses TIOCGWINSZ). On other files: requests that fill in
/// a struct (`/dev/fb0`'s), then requests whose argument is one `int`
/// (`/dev/dsp`'s), copied in and out as the request encodes; the inode
/// decides, `ENOTTY` if it has none.
fn ioctl<M: UserMemory>(
    context: &Context<M>,
    fd_value: u64,
    request: u64,
    argument: u64,
) -> Result<u64, Errno> {
    let file = context.files.get(fd(fd_value)?)?;
    if let Some(console) = file
        .inode
        .as_any()
        .downcast_ref::<crate::fs::devfs::ConsoleFile>()
    {
        console.check_current()?;
        match request {
            abi::TCGETS => context
                .memory
                .write(argument, &abi::console_termios(console.echo()?))?,
            abi::TCSETS | abi::TCSETSF => {
                let mut settings = [0; abi::TERMIOS_SIZE];
                context.memory.read(argument, &mut settings)?;
                let local_flags = u32::from_le_bytes(settings[12..16].try_into().unwrap());
                let echo = local_flags & abi::ECHO != 0;
                if settings != abi::console_termios(echo) {
                    return Err(Errno::EINVAL);
                }
                console.set_echo(echo, request == abi::TCSETSF)?;
            }
            abi::TIOCGWINSZ => context
                .memory
                .write(argument, &abi::console_window_size())?,
            abi::TIOCSCTTY if argument == 0 => {
                console.attach(ProcessId(context.process.getpid()), context.process.job(0)?)?
            }
            abi::TIOCSCTTY => return Err(Errno::EPERM),
            abi::TIOCGPGRP => {
                let group = console.foreground(context.process.job(0)?)?;
                context
                    .memory
                    .write(argument, &(group.0 as i32).to_le_bytes())?;
            }
            abi::TIOCSPGRP => {
                let mut bytes = [0; 4];
                context.memory.read(argument, &mut bytes)?;
                let group = i32::from_le_bytes(bytes);
                if group <= 0 {
                    return Err(Errno::EINVAL);
                }
                console.set_foreground(
                    context.process.job(0)?,
                    ProcessId(group as u64),
                    |job| context.process.has_group(job),
                )?;
            }
            abi::SAEOS_CONSOLE_RENEW => {
                if context.process.getpid() != 1 || context.process.credentials().uid != 0 {
                    return Err(Errno::EPERM);
                }
                console.renew()?;
            }
            _ => return Err(Errno::ENOTTY),
        }
        return Ok(0);
    }
    // Requests that fill in a struct (the fbdev queries).
    if let Some(bytes) = file.inode.ioctl_out(request)? {
        context.memory.write(argument, &bytes)?;
        return Ok(0);
    }
    let copies = abi::ioctl_int(request)?;
    let mut value = [0u8; 4];
    if copies.is_some_and(|copies| copies.copy_in) {
        context.memory.read(argument, &mut value)?;
    }
    let mut value = i32::from_le_bytes(value);
    file.inode.ioctl(request, &mut value)?;
    if copies.is_some_and(|copies| copies.copy_out) {
        context.memory.write(argument, &value.to_le_bytes())?;
    }
    Ok(0)
}

/// `getcwd(buf, size)`: the path and its NUL; returns the length written
/// (with the NUL), `ERANGE` if it does not fit.
fn getcwd<M: UserMemory>(context: &Context<M>, buffer: u64, size: u64) -> Result<u64, Errno> {
    let mut cwd = context.process.cwd().into_bytes();
    cwd.push(0);
    if (cwd.len() as u64) > size {
        return Err(Errno::ERANGE);
    }
    context.memory.write(buffer, &cwd)?;
    Ok(cwd.len() as u64)
}

fn chdir<M: UserMemory>(context: &Context<M>, path_address: u64) -> Result<u64, Errno> {
    let path = path(context, path_address)?;
    let directory = context.vfs.chdir(&path, &context.process.credentials())?;
    context.process.set_cwd(directory);
    Ok(0)
}

fn read<M: UserMemory>(
    context: &Context<M>,
    fd_value: u64,
    buffer: u64,
    count: u64,
) -> Result<u64, Errno> {
    let fd = fd(fd_value)?;
    let count = usize::try_from(count)
        .unwrap_or(usize::MAX)
        .min(MAX_TRANSFER);
    // Check the destination first, so a bad pointer does not consume data.
    check_range(buffer, count)?;
    #[cfg(all(feature = "net", not(host_model)))]
    if let Some(read) = net::read_stream(context, fd, buffer, count)? {
        return Ok(read);
    }
    let mut data = alloc::vec![0u8; count];
    let read = context.vfs.read(context.files, fd, &mut data)?;
    if let Err(error) = context.memory.write(buffer, &data[..read]) {
        // Nothing reached the caller, so give the data back: the position
        // only advances by what was copied, as on Linux. (Devices have no
        // position; their data is gone either way.)
        let _ = context.vfs.lseek(
            context.files,
            fd,
            -(read as i64),
            crate::fs::Whence::Current,
        );
        return Err(error);
    }
    Ok(read as u64)
}

fn write<M: UserMemory>(
    context: &Context<M>,
    fd_value: u64,
    buffer: u64,
    count: u64,
) -> Result<u64, Errno> {
    let fd = fd(fd_value)?;
    let count = usize::try_from(count)
        .unwrap_or(usize::MAX)
        .min(MAX_TRANSFER);
    check_range(buffer, count)?;
    let mut data = alloc::vec![0u8; count];
    context.memory.read(buffer, &mut data)?;
    Ok(context.vfs.write(context.files, fd, &data)? as u64)
}

fn open<M: UserMemory>(
    context: &Context<M>,
    path_address: u64,
    flags: u64,
    mode: u16,
) -> Result<u64, Errno> {
    let flags = abi::open_flags(flags)?;
    let path = path(context, path_address)?;
    let credentials = context.process.credentials();
    Ok(u64::from(context.vfs.open_as(
        context.files,
        &path,
        flags,
        mode,
        &credentials,
    )?))
}

fn stat<M: UserMemory>(context: &Context<M>, path_address: u64, buffer: u64) -> Result<u64, Errno> {
    let path = path(context, path_address)?;
    let stat = context.vfs.stat_as(&path, &context.process.credentials())?;
    context.memory.write(buffer, &abi::encode_stat(&stat))?;
    Ok(0)
}

fn lseek<M: UserMemory>(
    context: &Context<M>,
    fd_value: u64,
    offset: u64,
    whence: u64,
) -> Result<u64, Errno> {
    let fd = fd(fd_value)?;
    context
        .vfs
        .lseek(context.files, fd, offset as i64, abi::whence(whence)?)
}

fn wait4<M: UserMemory>(
    context: &Context<M>,
    pid: u64,
    status: u64,
    options: u64,
    _rusage: u64,
) -> Result<u64, Errno> {
    // WUNTRACED, WCONTINUED and the like come with signals.
    const WNOHANG: u64 = 1;
    if options & !WNOHANG != 0 {
        return Err(Errno::EINVAL);
    }
    let pid = match pid as i64 {
        -1 => None,
        pid if pid > 0 => Some(pid as u64),
        // Process groups do not exist yet.
        _ => return Err(Errno::EINVAL),
    };
    if status != 0 {
        check_range(status, 4)?;
    }
    let Some((child, code)) = context.process.wait(pid, options & WNOHANG != 0)? else {
        // WNOHANG and no child has exited yet.
        return Ok(0);
    };
    if status != 0 {
        context
            .memory
            .write(status, &abi::exit_status_word(code).to_le_bytes())?;
    }
    Ok(child)
}

fn getdents64<M: UserMemory>(
    context: &Context<M>,
    fd_value: u64,
    buffer: u64,
    count: u64,
) -> Result<u64, Errno> {
    let fd = fd(fd_value)?;
    let count = usize::try_from(count)
        .unwrap_or(usize::MAX)
        .min(MAX_TRANSFER);
    check_range(buffer, count)?;
    let mut encoded = Vec::new();
    let mut too_small = false;
    // Take entries only while they fit, so the next call resumes after the
    // last one returned.
    context
        .vfs
        .readdir_with(context.files, fd, |position, entry| {
            if encoded.len() + abi::dirent_size(&entry.name) > count {
                too_small = encoded.is_empty();
                return false;
            }
            abi::encode_dirent(&mut encoded, entry, position + 1);
            true
        })?;
    if too_small {
        return Err(Errno::EINVAL);
    }
    context.memory.write(buffer, &encoded)?;
    Ok(encoded.len() as u64)
}

#[cfg(not(host_model))]
mod kernel {
    use super::{
        Context, CredentialChange, Credentials, Outcome, ProcessOps, Protection, dispatch,
    };
    use crate::arch::x86_64::syscall::UserFrame;
    use crate::fs::Errno;
    use crate::mm::uaccess::KernelUserMemory;
    use crate::mm::user_memory;
    use crate::process::Job;
    use crate::scheduler::PROCESSES;
    use crate::task::ProcessId;

    struct CurrentProcess;

    impl ProcessOps for CurrentProcess {
        fn getpid(&self) -> u64 {
            current_process().map_or(0, |process| process.0)
        }

        fn getppid(&self) -> u64 {
            let Some(process) = current_process() else {
                return 0;
            };
            crate::scheduler::PROCESSES
                .lock()
                .process(process)
                .and_then(|record| record.parent)
                .map_or(0, |parent| parent.0)
        }

        fn job(&self, pid: i32) -> Result<Job, Errno> {
            let pid = process_id(pid)?;
            PROCESSES
                .lock()
                .process(pid)
                .map(|process| process.job)
                .ok_or(Errno::ESRCH)
        }

        fn create_session(&self) -> Result<u64, Errno> {
            let pid = process_id(0)?;
            PROCESSES
                .lock()
                .create_session(pid)
                .map(|session| session.0)
        }

        fn set_group(&self, pid: i32, pgid: i32) -> Result<(), Errno> {
            if pgid < 0 {
                return Err(Errno::EINVAL);
            }
            let caller = process_id(0)?;
            let pid = process_id(pid)?;
            let group = if pgid == 0 {
                pid
            } else {
                ProcessId(pgid as u64)
            };
            PROCESSES.lock().set_group(caller, pid, group)?;
            // A parent can move a child that is already blocked in a read.
            crate::scheduler::wake_all(&crate::drivers::keyboard::KEY_WAIT);
            Ok(())
        }

        fn has_group(&self, job: Job) -> bool {
            PROCESSES.lock().has_group(job)
        }

        fn ignores_sigint(&self) -> bool {
            let pid = current_process().expect("sigaction without a process");
            PROCESSES
                .lock()
                .process(pid)
                .expect("current process exists")
                .ignore_sigint
        }

        fn ignore_sigint(&self, ignore: bool) {
            let pid = current_process().expect("sigaction without a process");
            let mut table = PROCESSES.lock();
            let process = table.process_mut(pid).expect("current process exists");
            process.ignore_sigint = ignore;
            if ignore {
                process.pending_sigint = false;
            }
        }

        fn credentials(&self) -> Credentials {
            let pid = current_process().expect("syscall is running in a process");
            let processes = crate::scheduler::PROCESSES.lock();
            processes
                .process(pid)
                .expect("current process exists")
                .credentials
                .clone()
        }

        fn change_credentials(&self, change: CredentialChange) -> Result<(), Errno> {
            let pid = current_process().ok_or(Errno::ENOSYS)?;
            let mut processes = crate::scheduler::PROCESSES.lock();
            change.apply(&mut processes.process_mut(pid).ok_or(Errno::ENOSYS)?.credentials)
        }

        fn wait(&self, pid: Option<u64>, no_hang: bool) -> Result<Option<(u64, i32)>, Errno> {
            crate::scheduler::wait_for_child(pid.map(ProcessId), no_hang)
                .map(|ready| ready.map(|(child, status)| (child.0, status.0)))
                .map_err(|error| match error {
                    crate::scheduler::WaitError::NoChild => Errno::ECHILD,
                    crate::scheduler::WaitError::Interrupted => Errno::EINTR,
                })
        }

        fn fork(&self) -> Result<u64, Errno> {
            let frame = current_user_frame().ok_or(Errno::ENOSYS)?;
            let task = crate::scheduler::current().ok_or(Errno::ENOSYS)?;
            let (name, space, fs_base) = crate::scheduler::with_scheduler(|scheduler| {
                scheduler
                    .task(task)
                    .map(|task| (task.name, task.address_space, task.fs_base))
            })
            .ok_or(Errno::ENOSYS)?;
            let space = space.ok_or(Errno::ENOSYS)?;
            let (child_space, map) = crate::mm::address_space::with_owned_mut(space, |owned| {
                owned
                    .space
                    .fork_cow()
                    .map(|child| (child, owned.map.clone()))
            })
            .map_err(|_| Errno::ENOMEM)?
            .map_err(|_| Errno::ENOMEM)?;
            // The FPU registers are live (the kernel never touches them).
            let mut fpu = crate::task::FpuState::INITIAL;
            unsafe { crate::arch::x86_64::fpu::save(&mut fpu) };
            let process = current_process().ok_or(Errno::ENOSYS)?;
            let (files, cwd) = {
                let table = crate::scheduler::PROCESSES.lock();
                let record = table.process(process).ok_or(Errno::ENOSYS)?;
                (record.files.clone(), record.cwd.clone())
            };
            let child = crate::scheduler::spawn_forked(
                name,
                child_space,
                map,
                frame,
                fpu,
                fs_base,
                files.fork(),
                cwd,
            );
            Ok(child.0)
        }

        fn execve(&self, path: &str, argv: &[&str], envp: &[&str]) -> Result<(), Errno> {
            let frame = current_user_frame_mut().ok_or(Errno::ENOSYS)?;
            let image = crate::exec::prepare_as(path, argv, envp, &self.credentials())?;
            // Past this point the old program is gone.
            let pid = current_process().expect("exec without a process");
            PROCESSES
                .lock()
                .process_mut(pid)
                .expect("current process exists")
                .has_execed = true;
            let (entry, stack_pointer) = crate::exec::install_current(image);
            *frame = UserFrame {
                rip: entry,
                cs: u64::from(crate::arch::x86_64::gdt::USER_CODE),
                rflags: 0x202,
                rsp: stack_pointer,
                ss: u64::from(crate::arch::x86_64::gdt::USER_DATA),
                ..UserFrame::ZERO
            };
            Ok(())
        }

        fn cwd(&self) -> alloc::string::String {
            current_process()
                .and_then(|process| {
                    crate::scheduler::PROCESSES
                        .lock()
                        .process(process)
                        .map(|record| record.cwd.clone())
                })
                .unwrap_or_else(|| alloc::string::String::from("/"))
        }

        fn set_cwd(&self, path: alloc::string::String) {
            if let Some(process) = current_process()
                && let Some(record) = crate::scheduler::PROCESSES.lock().process_mut(process)
            {
                record.cwd = path;
            }
        }

        fn brk(&self, address: u64) -> u64 {
            current_space().map_or(0, |space| user_memory::brk(space, address))
        }

        fn mmap(
            &self,
            hint: u64,
            length: u64,
            protection: Protection,
            fixed: bool,
        ) -> Result<u64, Errno> {
            user_memory::mmap(
                current_space().ok_or(Errno::ENOMEM)?,
                hint,
                length,
                protection,
                fixed,
            )
        }

        fn mmap_device(
            &self,
            hint: u64,
            length: u64,
            protection: Protection,
            physical: u64,
            fixed: bool,
        ) -> Result<u64, Errno> {
            user_memory::mmap_device(
                current_space().ok_or(Errno::ENOMEM)?,
                hint,
                length,
                protection,
                physical,
                fixed,
            )
        }

        fn munmap(&self, start: u64, length: u64) -> Result<(), Errno> {
            user_memory::munmap(current_space().ok_or(Errno::ENOMEM)?, start, length)
        }

        fn mprotect(&self, start: u64, length: u64, protection: Protection) -> Result<(), Errno> {
            user_memory::mprotect(
                current_space().ok_or(Errno::ENOMEM)?,
                start,
                length,
                protection,
            )
        }

        fn set_fs_base(&self, base: u64) {
            crate::scheduler::with_scheduler(|scheduler| {
                if let Some(task) = scheduler
                    .current()
                    .and_then(|task| scheduler.task_mut(task))
                {
                    task.fs_base = base;
                }
            });
            crate::arch::x86_64::cpu::set_fs_base(base);
        }

        fn fs_base(&self) -> u64 {
            crate::scheduler::with_scheduler(|scheduler| {
                scheduler
                    .current()
                    .and_then(|task| scheduler.task(task))
                    .map_or(0, |task| task.fs_base)
            })
        }

        fn monotonic_ns(&self) -> u64 {
            crate::time::now_ns()
        }

        fn realtime_ns(&self) -> Option<u64> {
            realtime_ns()
        }

        fn sleep_until_ns(&self, deadline: u64) {
            // Whole ticks, rounded up: a sleep never ends early, whichever
            // clock now_ns reads.
            const NANOS_PER_TICK: u64 = 1_000_000_000 / crate::time::TICK_HZ as u64;
            loop {
                let now = crate::time::now_ns();
                if now >= deadline || crate::scheduler::sigint_pending() {
                    return;
                }
                let ticks = (deadline - now).div_ceil(NANOS_PER_TICK);
                crate::scheduler::sleep_until_interruptible(
                    crate::time::ticks().saturating_add(ticks),
                );
            }
        }
    }

    /// The Unix time at boot in nanoseconds (0: not read yet), from the RTC
    /// the first time someone asks.
    static BOOT_EPOCH_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    fn realtime_ns() -> Option<u64> {
        use core::sync::atomic::Ordering;
        let monotonic = crate::time::now_ns();
        let mut epoch = BOOT_EPOCH_NS.load(Ordering::Relaxed);
        if epoch == 0 {
            let rtc = crate::time::read_rtc()?;
            let seconds = super::time::unix_seconds(
                i64::from(rtc.year),
                u32::from(rtc.month),
                u32::from(rtc.day),
                u32::from(rtc.hour),
                u32::from(rtc.minute),
                u32::from(rtc.second),
            );
            epoch = u64::try_from(seconds)
                .ok()?
                .saturating_mul(1_000_000_000)
                .saturating_sub(monotonic)
                .max(1);
            BOOT_EPOCH_NS.store(epoch, Ordering::Relaxed);
        }
        Some(epoch.saturating_add(monotonic))
    }

    /// The current task's saved user registers: a syscall from user mode
    /// pushed them at the top of its kernel stack. `None` when the caller is
    /// a kernel task (the boot test calls syscalls directly).
    fn current_user_frame_mut() -> Option<&'static mut UserFrame> {
        let task = crate::scheduler::current()?;
        let top = crate::scheduler::with_scheduler(|scheduler| {
            scheduler.task(task).map(|task| task.kernel_stack.top)
        })?;
        let frame = unsafe { &mut *((top - size_of::<UserFrame>() as u64) as *mut UserFrame) };
        crate::arch::x86_64::syscall::from_user(frame.cs).then_some(frame)
    }

    fn current_user_frame() -> Option<UserFrame> {
        current_user_frame_mut().map(|frame| *frame)
    }

    /// The current process's address space (its memory map lives with it).
    fn current_space() -> Option<crate::task::AddressSpaceId> {
        crate::scheduler::with_scheduler(|scheduler| {
            scheduler
                .current()
                .and_then(|task| scheduler.task(task))
                .and_then(|task| task.address_space)
        })
    }

    fn current_process() -> Option<ProcessId> {
        crate::scheduler::with_scheduler(|scheduler| {
            scheduler
                .current()
                .and_then(|task| scheduler.task(task))
                .and_then(|task| task.process_id)
        })
    }

    fn process_id(pid: i32) -> Result<ProcessId, Errno> {
        match pid {
            ..0 => Err(Errno::ESRCH),
            0 => current_process().ok_or(Errno::ESRCH),
            _ => Ok(ProcessId(pid as u64)),
        }
    }

    /// Run a syscall for the current task against its own address space and
    /// file table. Returns the value for rax; `exit` does not return.
    pub fn dispatch_current(number: u64, args: [u64; 6]) -> i64 {
        let files = match crate::fs::current_files() {
            Ok(files) => files,
            Err(error) => return -i64::from(error.code()),
        };
        let context = Context {
            memory: &KernelUserMemory,
            vfs: &crate::fs::VFS,
            files: &files,
            process: &CurrentProcess,
        };
        match dispatch(&context, number, args) {
            Outcome::Return(value) => value,
            Outcome::Exit(code) => {
                drop(files);
                crate::scheduler::exit(crate::task::ExitStatus(code))
            }
        }
    }
}

#[cfg(not(host_model))]
pub use kernel::dispatch_current;
