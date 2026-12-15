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
#[cfg(feature = "crypto-user-api")]
pub(crate) mod crypto;
mod descriptor;
#[cfg(not(host_model))]
mod local;
pub mod memory;
#[cfg(all(feature = "net", not(host_model)))]
mod net;
pub mod numbers;
mod signal;
pub mod time;

use crate::fs::credentials::{CredentialChange, Credentials, MAX_GROUPS};
use crate::fs::inode::DeviceMapping;
use crate::fs::terminal::Terminal;
use crate::fs::vfs::Vfs;
use crate::fs::{Errno, FileTable};
use crate::process::{Job, signals::SignalAction};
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
    fn signal_action(&self, signal: i32) -> SignalAction;
    fn set_signal_action(&self, signal: i32, action: SignalAction);
    fn signal_mask(&self) -> u64;
    fn terminate_child(&self, _pid: u64) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }
    fn signal_process(&self, _pid: u64, _signal: i32) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }
    fn signal_group(&self, _pgid: u64, _signal: i32) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }
    fn set_signal_mask(&self, mask: u64);
    fn credentials(&self) -> Credentials;
    fn file_creation_mask(&self, _replacement: Option<u16>) -> u16 {
        0
    }
    fn change_credentials(&self, change: CredentialChange) -> Result<(), Errno>;
    /// Wait for a child (`None`: any child) to exit; returns its pid and
    /// exit status, or `None` with `no_hang` when none has exited yet.
    fn wait(&self, pid: Option<u64>, no_hang: bool) -> Result<Option<(u64, i32)>, Errno>;
    /// Extended `wait4`: returns `(child_pid, raw_wait_status_word)`.
    fn wait_options(&self, target: i64, options: u64) -> Result<Option<(u64, i32)>, Errno> {
        let pid = match target {
            -1 => None,
            p if p > 0 => Some(p as u64),
            _ => return Err(Errno::ECHILD),
        };
        self.wait(pid, options & 1 != 0)
            .map(|res| res.map(|(child, code)| (child, abi::exit_status_word(code))))
    }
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
    fn mmap_file(
        &self,
        _hint: u64,
        _length: u64,
        _protection: Protection,
        _fixed: bool,
        _inode: alloc::sync::Arc<dyn crate::fs::Inode>,
        _offset: u64,
        _shared: bool,
    ) -> Result<u64, Errno> {
        Err(Errno::EINVAL)
    }
    /// Map borrowed device memory, shared; returns its
    /// address.
    fn mmap_device(
        &self,
        hint: u64,
        length: u64,
        protection: Protection,
        mapping: DeviceMapping,
        fixed: bool,
    ) -> Result<u64, Errno>;
    fn munmap(&self, start: u64, length: u64) -> Result<(), Errno>;
    fn mprotect(&self, start: u64, length: u64, protection: Protection) -> Result<(), Errno>;
    /// The calling thread's FS base (already validated as a user address).
    fn set_fs_base(&self, base: u64);
    fn fs_base(&self) -> u64;
    /// Nanoseconds since boot.
    fn monotonic_ns(&self) -> u64;
    /// Coarse (tick-resolution) nanoseconds since boot.
    fn monotonic_coarse_ns(&self) -> u64 {
        self.monotonic_ns()
    }
    /// Nanoseconds since the Unix epoch, if the wall-clock time is known.
    fn realtime_ns(&self) -> Option<u64>;
    /// Coarse (tick-resolution) nanoseconds since the Unix epoch.
    fn realtime_coarse_ns(&self) -> Option<u64> {
        self.realtime_ns()
    }
    /// Logical CPU index executing the current thread.
    fn current_cpu(&self) -> u32 {
        0
    }
    fn process_cpu_ns(&self) -> Option<u64> {
        None
    }
    /// Sleep until `monotonic_ns()` reaches `deadline` (at least that long).
    fn sleep_until_ns(&self, deadline: u64);
    /// The calling thread's unique ID.
    fn gettid(&self) -> u64 {
        self.getpid()
    }
    /// Voluntarily yield the current CPU.
    fn sched_yield(&self) {}
    /// Register `clear_child_tid` for the calling thread and return its TID.
    fn set_tid_address(&self, _tidptr: u64) -> u64 {
        self.gettid()
    }
    /// `clone`: create a thread (or fork-like child) per Linux `clone(2)` flags.
    fn clone_thread(
        &self,
        _flags: u64,
        _child_stack: u64,
        _parent_tidptr: u64,
        _child_tidptr: u64,
        _tls: u64,
    ) -> Result<u64, Errno> {
        Err(Errno::ENOSYS)
    }
    /// Block while `*uaddr == expected`, optionally timing out after `timeout_ns`.
    fn futex_wait(
        &self,
        _uaddr: u64,
        _expected: u32,
        _timeout_ns: Option<u64>,
    ) -> Result<(), Errno> {
        Err(Errno::ENOSYS)
    }
    /// Wake up to `max_wake` waiters parked on `uaddr`.
    fn futex_wake(&self, _uaddr: u64, _max_wake: u32) -> Result<u64, Errno> {
        Err(Errno::ENOSYS)
    }
    /// Send `signal` directly to thread `tid` within thread group `tgid`.
    fn tgkill(&self, _tgid: u64, _tid: u64, _signal: i32) -> Result<(), Errno> {
        Err(Errno::ENOSYS)
    }
}

pub struct Context<'a, M: UserMemory> {
    pub memory: &'a M,
    pub vfs: &'a Vfs,
    pub files: &'a FileTable,
    pub process: &'a dyn ProcessOps,
}

/// The result of a syscall. `exit` / `exit_group` do not return to the caller;
/// the caller (kernel glue) ends the thread or thread group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Return(i64),
    ExitThread(i32),
    ExitGroup(i32),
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
        PREAD64 | PWRITE64 => positioned_io(context, a0, a1, a2, a3, number == PWRITE64),
        READV => descriptor::readv(context, a0, a1, a2),
        WRITEV => descriptor::writev(context, a0, a1, a2),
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
        POLL => descriptor::poll(context, a0, a1, a2 as i32),
        #[cfg(not(host_model))]
        PSELECT6 => descriptor::pselect(context, args),
        PIPE2 => descriptor::pipe2(context, a0, a1),
        FCNTL => descriptor::fcntl(context, a0, a1, a2),
        FLOCK => descriptor::flock(context, a0, a1),
        EPOLL_CREATE1 => descriptor::epoll_create1(context, a0),
        EPOLL_CTL => descriptor::epoll_ctl(context, a0, a1, a2, a3),
        EPOLL_WAIT => descriptor::epoll_wait(context, a0, a1, a2 as i32, a3 as i32),
        EPOLL_PWAIT => descriptor::epoll_pwait(context, args),
        TIMERFD_CREATE => descriptor::timerfd_create(context, a0, a1),
        TIMERFD_SETTIME => descriptor::timerfd_settime(context, a0, a1, a2, a3),
        TIMERFD_GETTIME => descriptor::timerfd_gettime(context, a0, a1),
        EVENTFD2 => descriptor::eventfd2(context, a0, a1),
        SIGNALFD4 => descriptor::signalfd4(context, a0 as i32, a1, a2, a3),
        CLOCK_GETRES => time::clock_getres(context, a0, a1),
        FTRUNCATE if a1 as i64 >= 0 => fd(a0)
            .and_then(|fd| context.vfs.ftruncate(context.files, fd, a1))
            .map(|()| 0),
        FTRUNCATE => Err(Errno::EINVAL),
        LSEEK => lseek(context, a0, a1, a2),
        MMAP => memory::mmap(context, a0, a1, a2, a3, a4, a5),
        MPROTECT => memory::mprotect(context.process, a0, a1, a2),
        MUNMAP => memory::munmap(context.process, a0, a1),
        BRK => Ok(memory::brk(context.process, a0)),
        RT_SIGACTION => signal::action(context, a0 as i32, a1, a2, a3),
        RT_SIGPROCMASK => signal::mask(context, a0 as i32, a1, a2, a3),
        IOCTL => ioctl(context, a0, a1, a2),
        ACCESS if a1 <= 7 => path(context, a0).and_then(|name| {
            context
                .vfs
                .access(&name, a1 as u16, &context.process.credentials())
                .map(|()| 0)
        }),
        ACCESS => Err(Errno::EINVAL),
        SCHED_YIELD => {
            context.process.sched_yield();
            Ok(0)
        }
        ARCH_PRCTL => memory::arch_prctl(context, a0, a1),
        GETTID => Ok(context.process.gettid()),
        SET_TID_ADDRESS => Ok(context.process.set_tid_address(a0)),
        FUTEX => futex(context, a0, a1, a2, a3),
        CLONE => context.process.clone_thread(a0, a1, a2, a3, a4),
        TGKILL => tgkill(context, a0, a1, a2),
        #[cfg(feature = "crypto-user-api")]
        SOCKET if a0 == 38 => crypto::socket(context, a1, a2),
        #[cfg(feature = "crypto-user-api")]
        BIND if crypto::is_socket(context, a0) => crypto::bind(context, a0, a1, a2),
        #[cfg(feature = "crypto-user-api")]
        SETSOCKOPT if crypto::is_socket(context, a0) => crypto::setsockopt(context, args),
        #[cfg(feature = "crypto-user-api")]
        ACCEPT if crypto::is_socket(context, a0) => crypto::accept(context, a0, a1, a2, 0),
        #[cfg(feature = "crypto-user-api")]
        ACCEPT4 if crypto::is_socket(context, a0) => crypto::accept(context, a0, a1, a2, a3),
        #[cfg(feature = "crypto-user-api")]
        SENDMSG if crypto::is_socket(context, a0) => crypto::sendmsg(context, a0, a1, a2),
        #[cfg(feature = "crypto-user-api")]
        RECVMSG if crypto::is_socket(context, a0) => crypto::recvmsg(context, a0, a1, a2),
        #[cfg(feature = "crypto-user-api")]
        CONNECT | LISTEN | SHUTDOWN | SENDTO | RECVFROM if crypto::is_socket(context, a0) => {
            Err(Errno::EOPNOTSUPP)
        }
        #[cfg(not(host_model))]
        SOCKET if a0 == 1 => local::socket(context, a1, a2),
        #[cfg(not(host_model))]
        SOCKETPAIR => local::socketpair(context, a0, a1, a2, a3),
        #[cfg(not(host_model))]
        BIND if local::is_socket(context, a0) => local::bind(context, a0, a1, a2),
        #[cfg(not(host_model))]
        CONNECT if local::is_socket(context, a0) => local::connect(context, a0, a1, a2),
        #[cfg(not(host_model))]
        LISTEN if local::is_socket(context, a0) => local::listen(context, a0, a1),
        #[cfg(not(host_model))]
        ACCEPT if local::is_socket(context, a0) => local::accept(context, a0, a1, a2, 0),
        #[cfg(not(host_model))]
        ACCEPT4 if local::is_socket(context, a0) => local::accept(context, a0, a1, a2, a3),
        #[cfg(not(host_model))]
        GETSOCKOPT if local::is_socket(context, a0) => local::getsockopt(context, args),
        #[cfg(not(host_model))]
        SENDMSG => local::sendmsg(context, a0, a1, a2),
        #[cfg(not(host_model))]
        RECVMSG => local::recvmsg(context, a0, a1, a2),
        #[cfg(not(host_model))]
        SAEOS_SHM_CREATE => local::shm_create(context, a0, a1),
        #[cfg(not(host_model))]
        MEMFD_CREATE => local::memfd_create(context, a0, a1),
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
        #[cfg(any(not(feature = "net"), host_model))]
        SOCKET => Err(Errno::EAFNOSUPPORT),
        #[cfg(all(feature = "net", not(host_model)))]
        SETSOCKOPT => net::sockopt(context, args, false),
        #[cfg(any(not(feature = "net"), host_model))]
        SETSOCKOPT => fd(a0)
            .and_then(|fd| context.files.get(fd))
            .and_then(|file| {
                if file.inode.kind() == crate::fs::inode::InodeKind::Socket {
                    Err(Errno::EOPNOTSUPP)
                } else {
                    Err(Errno::ENOTSOCK)
                }
            }),
        #[cfg(all(feature = "net", not(host_model)))]
        GETSOCKNAME => net::name(context, a0, a1, a2, false),
        #[cfg(all(feature = "net", not(host_model)))]
        GETPEERNAME => net::name(context, a0, a1, a2, true),
        #[cfg(all(feature = "net", not(host_model)))]
        GETSOCKOPT => net::sockopt(context, args, true),
        GETPID => Ok(context.process.getpid()),
        GETPPID => Ok(context.process.getppid()),
        GETSID => context.process.job(a0 as i32).map(|job| job.session.0),
        GETPGID => context.process.job(a0 as i32).map(|job| job.group.0),
        SETSID => context.process.create_session(),
        SETPGID => context.process.set_group(a0 as i32, a1 as i32).map(|()| 0),
        GETUID => Ok(u64::from(context.process.credentials().real_uid)),
        GETEUID => Ok(u64::from(context.process.credentials().uid)),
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
        FCHDIR => fchdir(context, a0),
        UMASK => Ok(context
            .process
            .file_creation_mask(Some(a0 as u16 & 0o777))
            .into()),
        EXIT => return Outcome::ExitThread((a0 & 0xff) as i32),
        EXIT_GROUP => return Outcome::ExitGroup((a0 & 0xff) as i32),
        WAIT4 => wait4(context, a0, a1, a2, a3),
        KILL => kill_syscall(context, a0 as i64, a1),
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
                .mkdir_as(
                    &path,
                    a1 as u16 & !context.process.file_creation_mask(None),
                    &context.process.credentials(),
                )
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
        LSTAT => lstat(context, a0, a1),
        LINK => path(context, a0)
            .and_then(|old| Ok((old, path(context, a1)?)))
            .and_then(|(old, new)| {
                context
                    .vfs
                    .link_as(&old, &new, &context.process.credentials())
                    .map(|()| 0)
            }),
        SYMLINK => context
            .memory
            .read_cstr(a0, PATH_MAX - 1)
            .and_then(|target| Ok((target, path(context, a1)?)))
            .and_then(|(target, linkpath)| {
                context
                    .vfs
                    .symlink_as(&target, &linkpath, &context.process.credentials())
                    .map(|()| 0)
            }),
        READLINK => readlink(context, a0, a1, a2),
        FSYNC => fd(a0).and_then(|fd| context.vfs.fsync(context.files, fd, false).map(|()| 0)),
        FDATASYNC => fd(a0).and_then(|fd| context.vfs.fsync(context.files, fd, true).map(|()| 0)),
        SYNC => context.vfs.sync_all().map(|()| 0),
        MSYNC => msync_syscall(context, a0, a1, a2),
        STATFS => statfs_syscall(context, a0, a1),
        FSTATFS => fstatfs_syscall(context, a0, a1),
        UTIMES => utimes_syscall(context, a0, a1),
        OPENAT => openat_syscall(context, a0, a1, a2, a3),
        MKDIRAT => mkdirat_syscall(context, a0, a1, a2),
        FCHOWNAT => fchownat_syscall(context, a0, a1, a2, a3, a4),
        NEWFSTATAT => newfstatat_syscall(context, a0, a1, a2, a3),
        UNLINKAT => unlinkat_syscall(context, a0, a1, a2),
        RENAMEAT => renameat_syscall(context, a0, a1, a2, a3),
        LINKAT => linkat_syscall(context, a0, a1, a2, a3, a4),
        SYMLINKAT => symlinkat_syscall(context, a0, a1, a2),
        READLINKAT => readlinkat_syscall(context, a0, a1, a2, a3),
        FCHMODAT => fchmodat_syscall(context, a0, a1, a2, a3),
        FACCESSAT => faccessat_syscall(context, a0, a1, a2, a3),
        UTIMENSAT => utimensat_syscall(context, a0, a1, a2, a3),
        MOUNT => mount_syscall(context, a0, a1, a2, a3),
        UMOUNT2 => umount_syscall(context, a0),
        CHMOD => path(context, a0).and_then(|path| {
            context
                .vfs
                .chmod(&path, a1 as u16, &context.process.credentials())
                .map(|()| 0)
        }),
        FCHMOD => fd(a0).and_then(|fd| {
            context
                .vfs
                .fchmod(context.files, fd, a1 as u16, &context.process.credentials())
                .map(|()| 0)
        }),
        CHOWN => path(context, a0).and_then(|path| {
            let id = |raw: u64| (raw as u32 != u32::MAX).then_some(raw as u32);
            context
                .vfs
                .chown(&path, id(a1), id(a2), &context.process.credentials())
                .map(|()| 0)
        }),
        FCHOWN => fd(a0).and_then(|fd| {
            let id = |raw: u64| (raw as u32 != u32::MAX).then_some(raw as u32);
            context
                .vfs
                .fchown(
                    context.files,
                    fd,
                    id(a1),
                    id(a2),
                    &context.process.credentials(),
                )
                .map(|()| 0)
        }),
        LCHOWN => path(context, a0).and_then(|path| {
            let id = |raw: u64| (raw as u32 != u32::MAX).then_some(raw as u32);
            context
                .vfs
                .lchown(&path, id(a1), id(a2), &context.process.credentials())
                .map(|()| 0)
        }),
        GETDENTS64 => getdents64(context, a0, a1, a2),
        NANOSLEEP => time::nanosleep(context, a0, a1),
        CLOCK_GETTIME => time::clock_gettime(context, a0, a1),
        CLOCK_NANOSLEEP => time::clock_nanosleep(context, a0, a1, a2, a3),
        GETCPU => getcpu_syscall(context, a0, a1),
        _ => Err(Errno::ENOSYS),
    };
    result(value)
}

fn getcpu_syscall<M: UserMemory>(
    context: &Context<M>,
    cpu_ptr: u64,
    node_ptr: u64,
) -> Result<u64, Errno> {
    if cpu_ptr != 0 {
        context
            .memory
            .write(cpu_ptr, &context.process.current_cpu().to_le_bytes())?;
    }
    if node_ptr != 0 {
        context.memory.write(node_ptr, &0u32.to_le_bytes())?;
    }
    Ok(0)
}

fn lstat<M: UserMemory>(context: &Context<M>, path_ptr: u64, out_ptr: u64) -> Result<u64, Errno> {
    let resolved = path(context, path_ptr)?;
    let stat = context
        .vfs
        .lstat_as(&resolved, &context.process.credentials())?;
    let bytes = abi::encode_stat(&stat);
    context.memory.write(out_ptr, &bytes)?;
    Ok(0)
}

fn readlink<M: UserMemory>(
    context: &Context<M>,
    path_ptr: u64,
    buf_ptr: u64,
    buf_len: u64,
) -> Result<u64, Errno> {
    if buf_len == 0 {
        return Err(Errno::EINVAL);
    }
    let resolved = path(context, path_ptr)?;
    let target = context
        .vfs
        .readlink_as(&resolved, &context.process.credentials())?;
    let bytes = target.as_bytes();
    let count = bytes.len().min(buf_len as usize);
    context.memory.write(buf_ptr, &bytes[..count])?;
    Ok(count as u64)
}

fn mount_syscall<M: UserMemory>(
    context: &Context<M>,
    source_ptr: u64,
    target_ptr: u64,
    fstype_ptr: u64,
    flags: u64,
) -> Result<u64, Errno> {
    if context.process.credentials().uid != 0 {
        return Err(Errno::EPERM);
    }
    let target = path(context, target_ptr)?;
    let fstype = context.memory.read_cstr(fstype_ptr, 64)?;
    let read_only = flags & 1 != 0; // MS_RDONLY
    match fstype.as_str() {
        "ext2" => {
            let source = path(context, source_ptr)?;
            let dev_inode = context.vfs.lookup(&source)?;
            let device = dev_inode.as_block_device().ok_or(Errno::EINVAL)?;
            let fs = crate::fs::ext2::Ext2Fs::mount(device, read_only)?;
            context.vfs.mount(&target, fs)?;
            Ok(0)
        }
        "ramfs" => {
            context.vfs.mount(&target, crate::fs::ramfs::RamFs::new())?;
            Ok(0)
        }
        _ => Err(Errno::ENODEV),
    }
}

fn umount_syscall<M: UserMemory>(context: &Context<M>, target_ptr: u64) -> Result<u64, Errno> {
    if context.process.credentials().uid != 0 {
        return Err(Errno::EPERM);
    }
    let target = path(context, target_ptr)?;
    context.vfs.unmount(&target)?;
    Ok(0)
}

const AT_FDCWD: i32 = -100;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const AT_EMPTY_PATH: u64 = 0x1000;
const UTIME_NOW: i64 = 0x3fff_ffff;
const UTIME_OMIT: i64 = 0x3fff_fffe;

fn path_at<M: UserMemory>(
    context: &Context<M>,
    dirfd_raw: u64,
    path_ptr: u64,
) -> Result<String, Errno> {
    let raw = context.memory.read_cstr(path_ptr, PATH_MAX - 1)?;
    if raw.is_empty() {
        return Err(Errno::ENOENT);
    }
    if raw.starts_with('/') {
        return Ok(crate::fs::path::resolve("/", &raw));
    }
    let dirfd = dirfd_raw as i32;
    if dirfd == AT_FDCWD {
        return Ok(crate::fs::path::resolve(&context.process.cwd(), &raw));
    }
    let dir_file = context.files.get(fd(dirfd_raw)?)?;
    if dir_file.inode.kind() != crate::fs::InodeKind::Directory {
        return Err(Errno::ENOTDIR);
    }
    let base = dir_file.path.as_deref().ok_or(Errno::ENOENT)?;
    Ok(crate::fs::path::resolve(base, &raw))
}

fn msync_syscall<M: UserMemory>(
    context: &Context<M>,
    addr: u64,
    _len: u64,
    flags: u64,
) -> Result<u64, Errno> {
    if !addr.is_multiple_of(4096) || (flags & !0x7) != 0 {
        return Err(Errno::EINVAL);
    }
    // MS_SYNC (4): flush dirty pages across mounts.
    if flags & 4 != 0 {
        context.vfs.sync_all()?;
    }
    Ok(0)
}

fn statfs_syscall<M: UserMemory>(
    context: &Context<M>,
    path_ptr: u64,
    out_ptr: u64,
) -> Result<u64, Errno> {
    let resolved = path(context, path_ptr)?;
    let st = context
        .vfs
        .statfs(&resolved, &context.process.credentials())?;
    let bytes = abi::encode_statfs(&st);
    context.memory.write(out_ptr, &bytes)?;
    Ok(0)
}

fn fstatfs_syscall<M: UserMemory>(
    context: &Context<M>,
    fd_raw: u64,
    out_ptr: u64,
) -> Result<u64, Errno> {
    let st = context.vfs.fstatfs(context.files, fd(fd_raw)?)?;
    let bytes = abi::encode_statfs(&st);
    context.memory.write(out_ptr, &bytes)?;
    Ok(0)
}

fn parse_timespec_pair<M: UserMemory>(
    context: &Context<M>,
    times_ptr: u64,
) -> Result<(Option<u64>, Option<u64>), Errno> {
    let now = context.process.realtime_ns().unwrap_or(0);
    if times_ptr == 0 {
        return Ok((Some(now), Some(now)));
    }
    let mut raw = [0u8; 32];
    context.memory.read(times_ptr, &mut raw)?;
    let parse_one = |off: usize| -> Result<Option<u64>, Errno> {
        let sec = i64::from_le_bytes(raw[off..off + 8].try_into().unwrap());
        let nsec = i64::from_le_bytes(raw[off + 8..off + 16].try_into().unwrap());
        if nsec == UTIME_OMIT {
            Ok(None)
        } else if nsec == UTIME_NOW {
            Ok(Some(now))
        } else if !(0..1_000_000_000).contains(&nsec) || sec < 0 {
            Err(Errno::EINVAL)
        } else {
            Ok(Some(
                (sec as u64).saturating_mul(1_000_000_000) + nsec as u64,
            ))
        }
    };
    Ok((parse_one(0)?, parse_one(16)?))
}

fn utimes_syscall<M: UserMemory>(
    context: &Context<M>,
    path_ptr: u64,
    times_ptr: u64,
) -> Result<u64, Errno> {
    let resolved = path(context, path_ptr)?;
    let now = context.process.realtime_ns().unwrap_or(0);
    let (atime, mtime) = if times_ptr == 0 {
        (Some(now), Some(now))
    } else {
        let mut raw = [0u8; 32];
        context.memory.read(times_ptr, &mut raw)?;
        let parse_tv = |off: usize| -> Result<u64, Errno> {
            let sec = i64::from_le_bytes(raw[off..off + 8].try_into().unwrap());
            let usec = i64::from_le_bytes(raw[off + 8..off + 16].try_into().unwrap());
            if sec < 0 || !(0..1_000_000).contains(&usec) {
                return Err(Errno::EINVAL);
            }
            Ok((sec as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add((usec as u64) * 1000))
        };
        (Some(parse_tv(0)?), Some(parse_tv(16)?))
    };
    context.vfs.set_times_as(
        &resolved,
        atime,
        mtime,
        true,
        &context.process.credentials(),
    )?;
    Ok(0)
}

fn utimensat_syscall<M: UserMemory>(
    context: &Context<M>,
    dirfd_raw: u64,
    path_ptr: u64,
    times_ptr: u64,
    flags: u64,
) -> Result<u64, Errno> {
    let (atime, mtime) = parse_timespec_pair(context, times_ptr)?;
    if path_ptr == 0 {
        context.vfs.fset_times(
            context.files,
            fd(dirfd_raw)?,
            atime,
            mtime,
            &context.process.credentials(),
        )?;
        return Ok(0);
    }
    let resolved = path_at(context, dirfd_raw, path_ptr)?;
    let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
    context.vfs.set_times_as(
        &resolved,
        atime,
        mtime,
        follow,
        &context.process.credentials(),
    )?;
    Ok(0)
}

fn openat_syscall<M: UserMemory>(
    context: &Context<M>,
    dirfd_raw: u64,
    path_ptr: u64,
    flags_raw: u64,
    mode_raw: u64,
) -> Result<u64, Errno> {
    let resolved = path_at(context, dirfd_raw, path_ptr)?;
    let flags = abi::open_flags(flags_raw)?;
    let mode = mode_raw as u16 & !context.process.file_creation_mask(None);
    context
        .vfs
        .open_as(
            context.files,
            &resolved,
            flags,
            mode,
            &context.process.credentials(),
        )
        .map(u64::from)
}

fn mkdirat_syscall<M: UserMemory>(
    context: &Context<M>,
    dirfd_raw: u64,
    path_ptr: u64,
    mode_raw: u64,
) -> Result<u64, Errno> {
    let resolved = path_at(context, dirfd_raw, path_ptr)?;
    let mode = mode_raw as u16 & !context.process.file_creation_mask(None);
    context
        .vfs
        .mkdir_as(&resolved, mode, &context.process.credentials())
        .map(|()| 0)
}

fn fchownat_syscall<M: UserMemory>(
    context: &Context<M>,
    dirfd_raw: u64,
    path_ptr: u64,
    uid_raw: u64,
    gid_raw: u64,
    flags: u64,
) -> Result<u64, Errno> {
    let id = |raw: u64| (raw as u32 != u32::MAX).then_some(raw as u32);
    let uid = id(uid_raw);
    let gid = id(gid_raw);
    if flags & AT_EMPTY_PATH != 0
        && context
            .memory
            .read_cstr(path_ptr, 1)
            .is_ok_and(|s| s.is_empty())
    {
        return context
            .vfs
            .fchown(
                context.files,
                fd(dirfd_raw)?,
                uid,
                gid,
                &context.process.credentials(),
            )
            .map(|()| 0);
    }
    let resolved = path_at(context, dirfd_raw, path_ptr)?;
    if flags & AT_SYMLINK_NOFOLLOW != 0 {
        context
            .vfs
            .lchown(&resolved, uid, gid, &context.process.credentials())
            .map(|()| 0)
    } else {
        context
            .vfs
            .chown(&resolved, uid, gid, &context.process.credentials())
            .map(|()| 0)
    }
}

fn fchmodat_syscall<M: UserMemory>(
    context: &Context<M>,
    dirfd_raw: u64,
    path_ptr: u64,
    mode_raw: u64,
    flags: u64,
) -> Result<u64, Errno> {
    if flags & AT_SYMLINK_NOFOLLOW != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    let resolved = path_at(context, dirfd_raw, path_ptr)?;
    context
        .vfs
        .chmod(&resolved, mode_raw as u16, &context.process.credentials())
        .map(|()| 0)
}

fn faccessat_syscall<M: UserMemory>(
    context: &Context<M>,
    dirfd_raw: u64,
    path_ptr: u64,
    mode_raw: u64,
    _flags: u64,
) -> Result<u64, Errno> {
    if mode_raw > 7 {
        return Err(Errno::EINVAL);
    }
    let resolved = path_at(context, dirfd_raw, path_ptr)?;
    context
        .vfs
        .access(&resolved, mode_raw as u16, &context.process.credentials())
        .map(|()| 0)
}

fn newfstatat_syscall<M: UserMemory>(
    context: &Context<M>,
    dirfd_raw: u64,
    path_ptr: u64,
    out_ptr: u64,
    flags: u64,
) -> Result<u64, Errno> {
    let stat = if flags & AT_EMPTY_PATH != 0
        && context
            .memory
            .read_cstr(path_ptr, 1)
            .is_ok_and(|s| s.is_empty())
    {
        context.vfs.fstat(context.files, fd(dirfd_raw)?)?
    } else {
        let resolved = path_at(context, dirfd_raw, path_ptr)?;
        if flags & AT_SYMLINK_NOFOLLOW != 0 {
            context
                .vfs
                .lstat_as(&resolved, &context.process.credentials())?
        } else {
            context
                .vfs
                .stat_as(&resolved, &context.process.credentials())?
        }
    };
    let bytes = abi::encode_stat(&stat);
    context.memory.write(out_ptr, &bytes)?;
    Ok(0)
}

fn unlinkat_syscall<M: UserMemory>(
    context: &Context<M>,
    dirfd_raw: u64,
    path_ptr: u64,
    flags: u64,
) -> Result<u64, Errno> {
    let resolved = path_at(context, dirfd_raw, path_ptr)?;
    if flags & AT_REMOVEDIR != 0 {
        context
            .vfs
            .rmdir_as(&resolved, &context.process.credentials())
            .map(|()| 0)
    } else {
        context
            .vfs
            .unlink_as(&resolved, &context.process.credentials())
            .map(|()| 0)
    }
}

fn renameat_syscall<M: UserMemory>(
    context: &Context<M>,
    olddirfd: u64,
    oldpath_ptr: u64,
    newdirfd: u64,
    newpath_ptr: u64,
) -> Result<u64, Errno> {
    let old = path_at(context, olddirfd, oldpath_ptr)?;
    let new = path_at(context, newdirfd, newpath_ptr)?;
    context
        .vfs
        .rename_as(&old, &new, &context.process.credentials())
        .map(|()| 0)
}

fn linkat_syscall<M: UserMemory>(
    context: &Context<M>,
    olddirfd: u64,
    oldpath_ptr: u64,
    newdirfd: u64,
    newpath_ptr: u64,
    _flags: u64,
) -> Result<u64, Errno> {
    let old = path_at(context, olddirfd, oldpath_ptr)?;
    let new = path_at(context, newdirfd, newpath_ptr)?;
    context
        .vfs
        .link_as(&old, &new, &context.process.credentials())
        .map(|()| 0)
}

fn symlinkat_syscall<M: UserMemory>(
    context: &Context<M>,
    target_ptr: u64,
    newdirfd: u64,
    linkpath_ptr: u64,
) -> Result<u64, Errno> {
    let target = context.memory.read_cstr(target_ptr, PATH_MAX - 1)?;
    let linkpath = path_at(context, newdirfd, linkpath_ptr)?;
    context
        .vfs
        .symlink_as(&target, &linkpath, &context.process.credentials())
        .map(|()| 0)
}

fn readlinkat_syscall<M: UserMemory>(
    context: &Context<M>,
    dirfd_raw: u64,
    path_ptr: u64,
    buf_ptr: u64,
    buf_len: u64,
) -> Result<u64, Errno> {
    if buf_len == 0 {
        return Err(Errno::EINVAL);
    }
    let resolved = path_at(context, dirfd_raw, path_ptr)?;
    let target = context
        .vfs
        .readlink_as(&resolved, &context.process.credentials())?;
    let bytes = target.as_bytes();
    let count = bytes.len().min(buf_len as usize);
    context.memory.write(buf_ptr, &bytes[..count])?;
    Ok(count as u64)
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

/// `ioctl(fd, request, arg)`. Terminal and PTY requests use their own ABI.
/// Other files handle a struct output (fbdev) or one `int` (OSS), copied
/// according to the request encoding.
fn ioctl<M: UserMemory>(
    context: &Context<M>,
    fd_value: u64,
    request: u64,
    argument: u64,
) -> Result<u64, Errno> {
    let file = context.files.get(fd(fd_value)?)?;
    let inode = file.inode.as_any();
    #[cfg(not(host_model))]
    if request == abi::FIONREAD
        && let Some(socket) = inode.downcast_ref::<crate::fs::local::Socket>()
    {
        context
            .memory
            .write(argument, &socket.in_queue_bytes()?.to_le_bytes())?;
        return Ok(0);
    }
    #[cfg(not(host_model))]
    if request == abi::display::VT_OPEN_GPU {
        let seat = inode
            .downcast_ref::<crate::drivers::seat::SeatFile>()
            .ok_or(Errno::ENOTTY)?;
        let flags = crate::fs::OpenFlags::READ_WRITE
            | crate::fs::OpenFlags::NONBLOCK
            | crate::fs::OpenFlags::CLOEXEC;
        return context
            .files
            .insert(crate::fs::file::OpenFile::new(
                seat.open_gpu(argument as usize)?,
                flags,
            ))
            .map(u64::from);
    }
    if let Some(console) = inode.downcast_ref::<crate::fs::devfs::ConsoleFile>() {
        #[cfg(not(host_model))]
        if request == abi::display::VT_ACQUIRE {
            let seat = console.graphical(context.process.job(0)?)?;
            let flags = crate::fs::OpenFlags::READ
                | crate::fs::OpenFlags::NONBLOCK
                | crate::fs::OpenFlags::CLOEXEC;
            return context
                .files
                .insert(crate::fs::file::OpenFile::new(seat, flags))
                .map(u64::from);
        }
        if request == abi::SAEOS_CONSOLE_RENEW {
            console.check_current()?;
            if context.process.getpid() != 1 || context.process.credentials().uid != 0 {
                return Err(Errno::EPERM);
            }
            console.renew()?;
            return Ok(0);
        }
        match request {
            abi::TCGETS => context.memory.write(argument, &console.settings()?)?,
            abi::TCSETS | abi::TCSETSW | abi::TCSETSF => {
                let mut settings = [0; abi::TERMIOS_SIZE];
                context.memory.read(argument, &mut settings)?;
                console.set_settings(settings, request == abi::TCSETSF)?;
            }
            abi::TIOCGWINSZ => context.memory.write(argument, &console.window()?)?,
            abi::TIOCSWINSZ => {
                let mut window = [0; abi::WINSIZE_SIZE];
                context.memory.read(argument, &mut window)?;
                console.set_window(window)?;
            }
            abi::TCFLSH => console.flush(argument)?,
            abi::TCSBRK => {
                console.check_current()?;
            }
            abi::TCXONC => console.flow_control(argument)?,
            abi::FIONREAD => {
                let count = console.in_queue_bytes()?;
                context.memory.write(argument, &count.to_le_bytes())?;
            }
            abi::TIOCOUTQ => {
                let count = console.out_queue_bytes()?;
                context.memory.write(argument, &count.to_le_bytes())?;
            }
            abi::SAEOS_TTY_INDEX => {
                let id = console.tty_device_id()?;
                context.memory.write(argument, &id.to_le_bytes())?;
            }
            #[cfg(not(host_model))]
            abi::VT_GETSTATE => {
                console.check_current()?;
                let active = (crate::drivers::seat::active_vt() + 1) as u16;
                let mask = crate::drivers::seat::vt_state_mask();
                let mut state = [0u8; 6];
                state[0..2].copy_from_slice(&active.to_le_bytes());
                state[4..6].copy_from_slice(&mask.to_le_bytes());
                context.memory.write(argument, &state)?;
            }
            #[cfg(not(host_model))]
            abi::VT_ACTIVATE => {
                console.check_current()?;
                if argument == 0 {
                    return Err(Errno::EINVAL);
                }
                crate::drivers::seat::activate_vt((argument - 1) as usize)?;
            }
            #[cfg(not(host_model))]
            abi::VT_WAITACTIVE => {
                console.check_current()?;
                if argument == 0 {
                    return Err(Errno::EINVAL);
                }
                crate::drivers::seat::wait_active_vt((argument - 1) as usize)?;
            }
            #[cfg(not(host_model))]
            abi::KDGETMODE => {
                console.check_current()?;
                let mode: i32 = i32::from(crate::drivers::seat::is_graphics_mode(
                    crate::drivers::seat::active_vt(),
                ));
                context.memory.write(argument, &mode.to_le_bytes())?;
            }
            abi::KDSETMODE => {
                console.check_current()?;
                if argument > 1 {
                    return Err(Errno::EINVAL);
                }
            }
            _ => return terminal_ioctl(context, console, request, argument),
        }
        return Ok(0);
    }
    if let Some(slave) = inode.downcast_ref::<crate::fs::pty::PtySlave>() {
        match request {
            abi::TCGETS => context.memory.write(argument, &slave.settings()?)?,
            abi::TCSETS | abi::TCSETSW | abi::TCSETSF => {
                let mut settings = [0; abi::TERMIOS_SIZE];
                context.memory.read(argument, &mut settings)?;
                slave.set_settings(settings, request == abi::TCSETSF)?;
            }
            abi::TIOCGWINSZ => context.memory.write(argument, &slave.window()?)?,
            abi::TIOCSWINSZ => {
                let mut window = [0; abi::WINSIZE_SIZE];
                context.memory.read(argument, &mut window)?;
                slave.set_window(window)?;
            }
            abi::TIOCGPTN => {
                let _ = slave.settings()?;
                context
                    .memory
                    .write(argument, &slave.number().to_le_bytes())?;
            }
            abi::TCFLSH => slave.flush(argument)?,
            abi::TCSBRK => {
                let _ = slave.settings()?;
            }
            abi::TCXONC => slave.flow_control(argument)?,
            abi::FIONREAD => {
                let count = slave.in_queue_bytes()?;
                context.memory.write(argument, &count.to_le_bytes())?;
            }
            abi::TIOCOUTQ => {
                let count = slave.out_queue_bytes()?;
                context.memory.write(argument, &count.to_le_bytes())?;
            }
            _ => return terminal_ioctl(context, slave, request, argument),
        }
        return Ok(0);
    }
    if let Some(master) = inode.downcast_ref::<crate::fs::pty::PtyMaster>() {
        match request {
            abi::TIOCGWINSZ => context.memory.write(argument, &master.window()?)?,
            abi::TIOCSWINSZ => {
                let mut window = [0; abi::WINSIZE_SIZE];
                context.memory.read(argument, &mut window)?;
                master.set_window(window)?;
            }
            abi::TIOCGPTN => context
                .memory
                .write(argument, &master.number().to_le_bytes())?,
            abi::TIOCGPTLCK => context
                .memory
                .write(argument, &i32::from(master.slave_locked()).to_le_bytes())?,
            abi::TIOCSPTLCK => {
                let mut bytes = [0; 4];
                context.memory.read(argument, &mut bytes)?;
                master.lock_slave(i32::from_le_bytes(bytes) != 0);
            }
            abi::FIONREAD => {
                let count = master.in_queue_bytes()?;
                context.memory.write(argument, &count.to_le_bytes())?;
            }
            abi::TIOCOUTQ => {
                let count = master.out_queue_bytes()?;
                context.memory.write(argument, &count.to_le_bytes())?;
            }
            _ => return Err(Errno::ENOTTY),
        }
        return Ok(0);
    }
    if request == abi::SAEOS_FB_PRESENT {
        if !file.flags.contains(crate::fs::OpenFlags::WRITE) {
            return Err(Errno::EBADF);
        }
        let mut bytes = [0; abi::FB_PRESENT_SIZE];
        context.memory.read(argument, &mut bytes)?;
        file.inode.ioctl_in(request, &bytes)?;
        return Ok(0);
    }
    use abi::display;
    let (input, output, writable) = match request {
        display::GET_OUTPUT => (0, display::OUTPUT_SIZE, false),
        display::GET_MODE => (4, display::MODE_SIZE, false),
        display::GET_BUFFER => (4, display::BUFFER_SIZE, false),
        display::ACQUIRE | display::RELEASE => (0, 0, true),
        display::ALLOCATE | display::DESTROY => (4, 0, true),
        display::COMMIT => (display::COMMIT_SIZE, 0, true),
        display::GPU_INFO => (0, display::GPU_INFO_SIZE, false),
        display::GPU_OUTPUT => (4, display::GPU_OUTPUT_SIZE, false),
        display::GPU_MODE => (8, display::GPU_MODE_SIZE, false),
        display::GPU_CLAIM => (4, 0, true),
        display::GPU_ALLOCATE => (8, 0, true),
        display::GPU_BUFFER => (4, display::GPU_BUFFER_SIZE, false),
        display::GPU_SUBMIT => (display::GPU_SUBMIT_SIZE, 0, true),
        display::GPU_TOPOLOGY => (0, display::GPU_TOPOLOGY_SIZE, false),
        display::GPU_RESULT => (0, display::GPU_RESULT_SIZE, false),
        display::GPU_COMMIT => (display::GPU_COMMIT_SIZE, 0, true),
        abi::vfio::GET_INFO => (0, abi::vfio::GET_INFO_OUT_SIZE, false),
        abi::vfio::BIND_DEVICE => (
            abi::vfio::BIND_DEVICE_IN_SIZE,
            abi::vfio::BIND_DEVICE_OUT_SIZE,
            true,
        ),
        abi::vfio::DMA_MAP => (abi::vfio::DMA_MAP_IN_SIZE, 0, true),
        abi::vfio::DMA_UNMAP => (abi::vfio::DMA_UNMAP_IN_SIZE, 0, true),
        abi::vfio::ENABLE_IRQ => (
            abi::vfio::ENABLE_IRQ_IN_SIZE,
            abi::vfio::ENABLE_IRQ_OUT_SIZE,
            true,
        ),
        abi::vfio::DISABLE_IRQ => (0, 0, true),
        abi::vfio::GET_FAULTS => (0, abi::vfio::GET_FAULTS_OUT_SIZE, false),
        abi::vfio::RESET_DEVICE => (abi::vfio::RESET_DEVICE_IN_SIZE, 0, true),
        _ => (0, 0, false),
    };
    if input != 0 || output != 0 || writable {
        if writable && !file.flags.contains(crate::fs::OpenFlags::READ_WRITE) {
            return Err(Errno::EBADF);
        }
        if !writable && !file.flags.contains(crate::fs::OpenFlags::READ) {
            return Err(Errno::EBADF);
        }
        const MAX_RECORD: usize = if display::GPU_SUBMIT_SIZE > abi::vfio::MAX_RECORD_SIZE {
            display::GPU_SUBMIT_SIZE
        } else {
            abi::vfio::MAX_RECORD_SIZE
        };
        let mut record = [0; MAX_RECORD];
        if input != 0 {
            context.memory.read(argument, &mut record[..input])?;
        }
        if output != 0 {
            // Verify the full output buffer is mapped and writable BEFORE
            // calling a potentially mutating `ioctl_record` (e.g. BIND_DEVICE,
            // ENABLE_IRQ) so a bad output pointer never leaves partial state.
            let mut probe = [0u8; MAX_RECORD];
            context.memory.read(argument, &mut probe[..output])?;
            context.memory.write(argument, &probe[..output])?;
        }
        let result = file
            .inode
            .ioctl_record(request, &mut record[..input.max(output)])?;
        if output != 0 {
            context.memory.write(argument, &record[..output])?;
        }
        return Ok(result);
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

fn terminal_ioctl<M: UserMemory>(
    context: &Context<M>,
    terminal: &impl Terminal,
    request: u64,
    argument: u64,
) -> Result<u64, Errno> {
    terminal.with_terminal(|_| Ok(()))?;
    match request {
        abi::TCGETS => {
            context
                .memory
                .write(argument, &abi::terminal_termios(terminal.echo()?))?;
        }
        abi::TCSETS | abi::TCSETSF => {
            let mut settings = [0; abi::TERMIOS_SIZE];
            context.memory.read(argument, &mut settings)?;
            let local_flags = u32::from_le_bytes(settings[12..16].try_into().unwrap());
            let echo = local_flags & abi::ECHO != 0;
            if settings != abi::terminal_termios(echo) {
                return Err(Errno::EINVAL);
            }
            terminal.set_echo(echo, request == abi::TCSETSF)?;
        }
        abi::TIOCGWINSZ => context
            .memory
            .write(argument, &abi::terminal_window_size())?,
        abi::TIOCSCTTY if argument == 0 => {
            let pid = ProcessId(context.process.getpid());
            let job = context.process.job(0)?;
            terminal.attach_controlling(pid, job)?;
        }
        abi::TIOCSCTTY => return Err(Errno::EPERM),
        abi::TIOCNOTTY => {
            let pid = ProcessId(context.process.getpid());
            let caller = context.process.job(0)?;
            let fg = terminal.with_terminal(|state| state.detach_controlling(pid, caller))?;
            #[cfg(not(host_model))]
            if let Some(job) = fg {
                crate::scheduler::signal_group(job, crate::process::signals::SIGHUP);
                crate::scheduler::signal_group(job, crate::process::signals::SIGCONT);
            }
            #[cfg(host_model)]
            let _ = fg;
        }
        abi::TIOCGSID => {
            let caller = context.process.job(0)?;
            let sid = terminal.with_terminal(|state| state.session_id(caller))?;
            context
                .memory
                .write(argument, &(sid.0 as i32).to_le_bytes())?;
        }
        abi::TIOCGPGRP => {
            let caller = context.process.job(0)?;
            let group = terminal.with_terminal(|state| state.foreground(caller))?;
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
            let caller = context.process.job(0)?;
            terminal.with_terminal(|state| {
                state.set_foreground(caller, ProcessId(group as u64), |job| {
                    context.process.has_group(job)
                })
            })?;
        }
        _ => return Err(Errno::ENOTTY),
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

fn fchdir<M: UserMemory>(context: &Context<M>, dirfd_raw: u64) -> Result<u64, Errno> {
    let dir_file = context.files.get(fd(dirfd_raw)?)?;
    if dir_file.inode.kind() != crate::fs::InodeKind::Directory {
        return Err(Errno::ENOTDIR);
    }
    let base = dir_file.path.as_deref().ok_or(Errno::ENOENT)?;
    let directory = context.vfs.chdir(base, &context.process.credentials())?;
    context.process.set_cwd(directory);
    Ok(0)
}

fn read<M: UserMemory>(
    context: &Context<M>,
    fd_value: u64,
    buffer: u64,
    count: u64,
) -> Result<u64, Errno> {
    #[cfg(feature = "crypto-user-api")]
    if crypto::is_socket(context, fd_value) {
        return crypto::read(context, fd_value, buffer, count);
    }
    let fd = fd(fd_value)?;
    let requested = usize::try_from(count).unwrap_or(usize::MAX);
    let is_regular = context
        .files
        .get(fd)
        .is_ok_and(|file| file.inode.kind() == crate::fs::InodeKind::File);
    let limit = if is_regular {
        requested.min(16 * 1024 * 1024)
    } else {
        requested.min(MAX_TRANSFER)
    };
    // Check the destination first, so a bad pointer does not consume data.
    check_range(buffer, limit)?;
    #[cfg(all(feature = "net", not(host_model)))]
    if let Some(read) = net::read_stream(context, fd, buffer, limit)? {
        return Ok(read);
    }
    let mut data = alloc::vec![0u8; limit.min(MAX_TRANSFER)];
    let mut total = 0usize;
    while total < limit {
        let step = (limit - total).min(MAX_TRANSFER);
        let slice = &mut data[..step];
        let read = match context.vfs.read(context.files, fd, slice) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) if total > 0 => break,
            Err(error) => return Err(error),
        };
        if let Err(error) = context.memory.write(buffer + total as u64, &slice[..read]) {
            // Nothing from this chunk reached the caller, so rewind it.
            let _ = context.vfs.lseek(
                context.files,
                fd,
                -(read as i64),
                crate::fs::Whence::Current,
            );
            if total > 0 {
                break;
            }
            return Err(error);
        }
        total += read;
        if !is_regular || read < step {
            break;
        }
    }
    Ok(total as u64)
}

fn write<M: UserMemory>(
    context: &Context<M>,
    fd_value: u64,
    buffer: u64,
    count: u64,
) -> Result<u64, Errno> {
    #[cfg(feature = "crypto-user-api")]
    if crypto::is_socket(context, fd_value) {
        return crypto::write(context, fd_value, buffer, count);
    }
    let fd = fd(fd_value)?;
    let requested = usize::try_from(count).unwrap_or(usize::MAX);
    let is_regular = context
        .files
        .get(fd)
        .is_ok_and(|file| file.inode.kind() == crate::fs::InodeKind::File);
    let limit = if is_regular {
        requested.min(16 * 1024 * 1024)
    } else {
        requested.min(MAX_TRANSFER)
    };
    check_range(buffer, limit)?;
    let mut data = alloc::vec![0u8; limit.min(MAX_TRANSFER)];
    let mut total = 0usize;
    while total < limit {
        let step = (limit - total).min(MAX_TRANSFER);
        let slice = &mut data[..step];
        context.memory.read(buffer + total as u64, slice)?;
        #[cfg(all(feature = "net", not(host_model)))]
        if total == 0
            && let Some(written) = net::write_stream(context, fd, slice)?
        {
            return Ok(written);
        }
        let written =
            match context
                .vfs
                .write_as(context.files, fd, slice, &context.process.credentials())
            {
                Ok(n) => n,
                Err(_) if total > 0 => break,
                Err(error) => return Err(error),
            };
        total += written;
        if !is_regular || written < step {
            break;
        }
    }
    Ok(total as u64)
}

fn positioned_io<M: UserMemory>(
    context: &Context<M>,
    fd_value: u64,
    address: u64,
    count: u64,
    offset: u64,
    write: bool,
) -> Result<u64, Errno> {
    if (offset as i64) < 0 {
        return Err(Errno::EINVAL);
    }
    let fd = fd(fd_value)?;
    let count = count.min(MAX_TRANSFER as u64) as usize;
    check_range(address, count)?;
    let mut data = alloc::vec![0u8; count];
    let transferred = if write {
        context.memory.read(address, &mut data)?;
        context.vfs.write_at(
            context.files,
            fd,
            offset,
            &data,
            &context.process.credentials(),
        )?
    } else {
        let read = context.vfs.read_at(context.files, fd, offset, &mut data)?;
        context.memory.write(address, &data[..read])?;
        read
    };
    Ok(transferred as u64)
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
        mode & !context.process.file_creation_mask(None),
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

fn kill_syscall<M: UserMemory>(context: &Context<M>, pid: i64, signal: u64) -> Result<u64, Errno> {
    if signal > 64 {
        return Err(Errno::EINVAL);
    }
    let sig = signal as i32;
    if pid > 0 && pid <= i32::MAX as i64 {
        if sig == 9 {
            // Preserve direct-child fast path when caller is parent; fallback to signal_process.
            match context.process.terminate_child(pid as u64) {
                Ok(()) => return Ok(0),
                Err(Errno::EPERM) | Err(Errno::EOPNOTSUPP) => {
                    return context.process.signal_process(pid as u64, sig).map(|()| 0);
                }
                Err(err) => return Err(err),
            }
        }
        context.process.signal_process(pid as u64, sig).map(|()| 0)
    } else if pid == 0 {
        let pgid = context.process.job(0)?.group.0;
        context.process.signal_group(pgid, sig).map(|()| 0)
    } else if pid < -1 && -pid <= i32::MAX as i64 {
        context.process.signal_group((-pid) as u64, sig).map(|()| 0)
    } else {
        Err(Errno::EINVAL)
    }
}

fn wait4<M: UserMemory>(
    context: &Context<M>,
    pid: u64,
    status: u64,
    options: u64,
    _rusage: u64,
) -> Result<u64, Errno> {
    const WNOHANG: u64 = 1;
    const WUNTRACED: u64 = 2;
    const WCONTINUED: u64 = 8;
    if options & !(WNOHANG | WUNTRACED | WCONTINUED) != 0 {
        return Err(Errno::EINVAL);
    }
    let target = pid as i64;
    if target < i64::from(i32::MIN) || target > i64::from(i32::MAX) {
        return Err(Errno::EINVAL);
    }
    if status != 0 {
        check_range(status, 4)?;
    }
    let Some((child, word)) = context.process.wait_options(target, options)? else {
        // WNOHANG and no child state change is ready yet.
        return Ok(0);
    };
    if status != 0 {
        context.memory.write(status, &word.to_le_bytes())?;
    }
    Ok(child)
}

fn futex<M: UserMemory>(
    context: &Context<M>,
    uaddr: u64,
    op: u64,
    val: u64,
    timeout_ptr: u64,
) -> Result<u64, Errno> {
    const FUTEX_WAIT: u32 = 0;
    const FUTEX_WAKE: u32 = 1;
    const FUTEX_PRIVATE_FLAG: u32 = 128;

    let cmd = (op as u32) & !FUTEX_PRIVATE_FLAG;
    if cmd != FUTEX_WAIT && cmd != FUTEX_WAKE {
        return Err(Errno::ENOSYS);
    }
    if uaddr == 0 || uaddr & 3 != 0 {
        return Err(Errno::EINVAL);
    }
    check_range(uaddr, 4)?;
    match cmd {
        FUTEX_WAIT => {
            let timeout_ns = if timeout_ptr == 0 {
                None
            } else {
                let mut bytes = [0u8; 16];
                context.memory.read(timeout_ptr, &mut bytes)?;
                let sec = i64::from_le_bytes(bytes[0..8].try_into().unwrap());
                let nsec = i64::from_le_bytes(bytes[8..16].try_into().unwrap());
                if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
                    return Err(Errno::EINVAL);
                }
                let total_ns = (sec as u64)
                    .saturating_mul(1_000_000_000)
                    .saturating_add(nsec as u64);
                Some(total_ns)
            };
            context
                .process
                .futex_wait(uaddr, val as u32, timeout_ns)
                .map(|()| 0)
        }
        FUTEX_WAKE => {
            let max_wake = (val as i32).max(0) as u32;
            context.process.futex_wake(uaddr, max_wake)
        }
        _ => Err(Errno::ENOSYS),
    }
}

fn tgkill<M: UserMemory>(
    context: &Context<M>,
    tgid: u64,
    tid: u64,
    signal: u64,
) -> Result<u64, Errno> {
    let tgid = tgid as i32;
    let tid = tid as i32;
    let sig = signal as i32;
    if tgid <= 0 || tid <= 0 || sig < 0 {
        return Err(Errno::EINVAL);
    }
    context
        .process
        .tgkill(tgid as u64, tid as u64, sig)
        .map(|()| 0)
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
        Context, CredentialChange, Credentials, DeviceMapping, Outcome, ProcessOps, Protection,
        SignalAction, dispatch,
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
            crate::fs::physical_tty::wake_readers();
            crate::scheduler::wake_io();
            Ok(())
        }

        fn has_group(&self, job: Job) -> bool {
            PROCESSES.lock().has_group(job)
        }

        fn signal_action(&self, signal: i32) -> SignalAction {
            let pid = current_process().expect("sigaction without a process");
            PROCESSES
                .lock()
                .process(pid)
                .expect("current process exists")
                .signals
                .action(signal)
        }

        fn set_signal_action(&self, signal: i32, action: SignalAction) {
            crate::scheduler::set_signal_action(signal, action);
        }

        fn terminate_child(&self, pid: u64) -> Result<(), Errno> {
            crate::scheduler::terminate_child(process_id(0)?, ProcessId(pid))
        }

        fn signal_process(&self, pid: u64, signal: i32) -> Result<(), Errno> {
            crate::scheduler::signal_process(ProcessId(pid), signal)
        }

        fn signal_group(&self, pgid: u64, signal: i32) -> Result<(), Errno> {
            crate::scheduler::kill_process_group(ProcessId(pgid), signal)
        }

        fn signal_mask(&self) -> u64 {
            crate::scheduler::current_signal_mask()
        }

        fn set_signal_mask(&self, mask: u64) {
            crate::scheduler::set_current_signal_mask(mask);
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

        fn file_creation_mask(&self, replacement: Option<u16>) -> u16 {
            let pid = current_process().expect("syscall is running in a process");
            let mut table = crate::scheduler::PROCESSES.lock();
            let process = table.process_mut(pid).expect("current process exists");
            replacement.map_or(process.file_creation_mask, |mask| {
                core::mem::replace(&mut process.file_creation_mask, mask)
            })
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

        fn wait_options(&self, target: i64, options: u64) -> Result<Option<(u64, i32)>, Errno> {
            use crate::process::{WaitEvent, WaitOptions, WaitTarget};
            let target = if target == -1 {
                WaitTarget::Any
            } else if target > 0 {
                WaitTarget::Pid(ProcessId(target as u64))
            } else if target == 0 {
                WaitTarget::Pgid(self.job(0)?.group)
            } else {
                WaitTarget::Pgid(ProcessId((-target) as u64))
            };
            let opts = WaitOptions {
                no_hang: options & 1 != 0,
                untraced: options & 2 != 0,
                continued: options & 8 != 0,
            };
            crate::scheduler::wait_for_child_options(target, opts)
                .map(|ready| {
                    ready.map(|event| match event {
                        WaitEvent::Exited(pid, status) => {
                            (pid.0, super::abi::exit_status_word(status.0))
                        }
                        WaitEvent::Stopped(pid, sig) => {
                            (pid.0, super::abi::stopped_status_word(sig))
                        }
                        WaitEvent::Continued(pid) => (pid.0, super::abi::CONTINUED_STATUS_WORD),
                    })
                })
                .map_err(|error| match error {
                    crate::scheduler::WaitError::NoChild => Errno::ECHILD,
                    crate::scheduler::WaitError::Interrupted => Errno::EINTR,
                })
        }

        fn fork(&self) -> Result<u64, Errno> {
            if crate::scheduler::thread_should_stop() {
                return Err(Errno::EINTR);
            }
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
                owned.space.fork_cow().map(|(child, skipped_dontfork)| {
                    let mut child_map = owned.map.clone();
                    for page in skipped_dontfork {
                        child_map.remove(page, page + crate::mm::vma::PAGE_SIZE);
                    }
                    (child, child_map)
                })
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
            )?;
            Ok(child.0)
        }

        fn execve(&self, path: &str, argv: &[&str], envp: &[&str]) -> Result<(), Errno> {
            let frame = current_user_frame_mut().ok_or(Errno::ENOSYS)?;
            let image = crate::exec::prepare_as(path, argv, envp, &self.credentials())?;
            // Terminate all sibling threads and wait for the reaper to drop
            // their references to the old address space before committing.
            crate::scheduler::terminate_siblings_for_exec()?;
            // Past this point the old program is gone.
            let pid = current_process().expect("exec without a process");
            let (files, ignored) = {
                let mut processes = PROCESSES.lock();
                let process = processes.process_mut(pid).expect("current process exists");
                process.has_execed = true;
                process.credentials.apply_setuid(image.setuid);
                process.signals.reset_for_exec();
                (process.files.clone(), process.signals.ignored_mask())
            };
            crate::scheduler::with_scheduler(|scheduler| {
                if let Some(current) = scheduler.current()
                    && let Some(task) = scheduler.task_mut(current)
                {
                    task.pending_signals &= !ignored;
                }
            });
            files.close_exec_descriptors();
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

        fn mmap_file(
            &self,
            hint: u64,
            length: u64,
            protection: Protection,
            fixed: bool,
            inode: alloc::sync::Arc<dyn crate::fs::Inode>,
            offset: u64,
            shared: bool,
        ) -> Result<u64, Errno> {
            user_memory::mmap_file(
                current_space().ok_or(Errno::ENOMEM)?,
                hint,
                length,
                protection,
                fixed,
                inode,
                offset,
                shared,
            )
        }

        fn mmap_device(
            &self,
            hint: u64,
            length: u64,
            protection: Protection,
            mapping: DeviceMapping,
            fixed: bool,
        ) -> Result<u64, Errno> {
            user_memory::mmap_device(
                current_space().ok_or(Errno::ENOMEM)?,
                hint,
                length,
                protection,
                mapping,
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

        fn monotonic_coarse_ns(&self) -> u64 {
            crate::time::ticks_ns()
        }

        fn realtime_ns(&self) -> Option<u64> {
            crate::time::realtime_ns()
        }

        fn realtime_coarse_ns(&self) -> Option<u64> {
            crate::time::realtime_coarse_ns()
        }

        fn current_cpu(&self) -> u32 {
            crate::arch::x86_64::percpu::cpu_index() as u32
        }

        fn process_cpu_ns(&self) -> Option<u64> {
            crate::scheduler::with_scheduler(|scheduler| {
                let pid = scheduler.task(scheduler.current()?)?.process_id?;
                let processes = PROCESSES.lock();
                let process = processes.process(pid)?;
                let now = crate::time::now_ns();
                Some(
                    process
                        .threads
                        .iter()
                        .filter_map(|&id| scheduler.task(id))
                        .fold(process.retired_cpu_ns, |total, thread| {
                            total.saturating_add(thread.cpu_time_ns(now))
                        }),
                )
            })
        }

        fn sleep_until_ns(&self, deadline: u64) {
            // Whole ticks, rounded up: a sleep never ends early, whichever
            // clock now_ns reads.
            const NANOS_PER_TICK: u64 = 1_000_000_000 / crate::time::TICK_HZ as u64;
            loop {
                let now = crate::time::now_ns();
                if now >= deadline || crate::scheduler::signal_pending() {
                    return;
                }
                let ticks = (deadline - now).div_ceil(NANOS_PER_TICK);
                crate::scheduler::sleep_until_interruptible(
                    crate::time::ticks().saturating_add(ticks),
                );
            }
        }

        fn gettid(&self) -> u64 {
            crate::scheduler::current().map_or(0, |tid| tid.0)
        }

        fn sched_yield(&self) {
            crate::scheduler::yield_now();
        }

        fn set_tid_address(&self, tidptr: u64) -> u64 {
            let addr = (tidptr != 0 && super::check_range(tidptr, 4).is_ok()).then_some(tidptr);
            crate::scheduler::set_clear_child_tid(addr)
        }

        fn clone_thread(
            &self,
            flags: u64,
            child_stack: u64,
            parent_tidptr: u64,
            child_tidptr: u64,
            tls: u64,
        ) -> Result<u64, Errno> {
            const CLONE_VM: u64 = 0x0000_0100;
            const CLONE_FS: u64 = 0x0000_0200;
            const CLONE_FILES: u64 = 0x0000_0400;
            const CLONE_SIGHAND: u64 = 0x0000_0800;
            const CLONE_THREAD: u64 = 0x0001_0000;
            const CLONE_SYSVSEM: u64 = 0x0004_0000;
            const CLONE_SETTLS: u64 = 0x0008_0000;
            const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
            const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
            const CLONE_DETACHED: u64 = 0x0040_0000;
            const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
            const SIGCHLD: u64 = 17;

            // Fork-like clone(SIGCHLD, 0, ...) fallback.
            if flags & !0xff == 0 && (flags == 0 || flags == SIGCHLD) && child_stack == 0 {
                return self.fork();
            }

            const REQUIRED: u64 = CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD;
            const ALLOWED: u64 = REQUIRED
                | CLONE_SYSVSEM
                | CLONE_SETTLS
                | CLONE_PARENT_SETTID
                | CLONE_CHILD_CLEARTID
                | CLONE_DETACHED
                | CLONE_CHILD_SETTID
                | 0xff;
            if (flags & REQUIRED) != REQUIRED || (flags & !ALLOWED) != 0 {
                return Err(Errno::EINVAL);
            }
            if child_stack == 0 || super::check_range(child_stack, 8).is_err() {
                return Err(Errno::EINVAL);
            }
            if flags & CLONE_SETTLS != 0 {
                super::check_range(tls, 0).map_err(|_| Errno::EPERM)?;
            }

            let mut frame = current_user_frame().ok_or(Errno::ENOSYS)?;
            frame.rsp = child_stack;

            let task = crate::scheduler::current().ok_or(Errno::ENOSYS)?;
            let name =
                crate::scheduler::with_scheduler(|scheduler| scheduler.task(task).map(|t| t.name))
                    .ok_or(Errno::ENOSYS)?;

            let mut fpu = crate::task::FpuState::INITIAL;
            unsafe { crate::arch::x86_64::fpu::save(&mut fpu) };

            let fs_base = if flags & CLONE_SETTLS != 0 {
                tls
            } else {
                self.fs_base()
            };
            let parent_tid = (flags & CLONE_PARENT_SETTID != 0).then_some(parent_tidptr);
            let child_tid = (flags & CLONE_CHILD_SETTID != 0).then_some(child_tidptr);
            let clear_tid =
                (flags & CLONE_CHILD_CLEARTID != 0 && child_tidptr != 0).then_some(child_tidptr);

            let tid = crate::scheduler::spawn_thread(
                name, frame, fpu, fs_base, parent_tid, child_tid, clear_tid,
            )?;
            Ok(tid.0)
        }

        fn futex_wait(
            &self,
            uaddr: u64,
            expected: u32,
            timeout_ns: Option<u64>,
        ) -> Result<(), Errno> {
            let space = crate::scheduler::current_address_space().ok_or(Errno::EINVAL)?;
            crate::scheduler::futex::wait(space, uaddr, expected, timeout_ns)
        }

        fn futex_wake(&self, uaddr: u64, max_wake: u32) -> Result<u64, Errno> {
            let space = crate::scheduler::current_address_space().ok_or(Errno::EINVAL)?;
            Ok(crate::scheduler::futex::wake(space, uaddr, max_wake as usize) as u64)
        }

        fn tgkill(&self, tgid: u64, tid: u64, signal: i32) -> Result<(), Errno> {
            crate::scheduler::tgkill(ProcessId(tgid), crate::task::TaskId(tid), signal)
        }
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
            Outcome::ExitThread(code) => {
                drop(files);
                crate::scheduler::exit_thread(crate::task::ExitStatus(code))
            }
            Outcome::ExitGroup(code) => {
                drop(files);
                crate::scheduler::exit_group(crate::task::ExitStatus(code))
            }
        }
    }
}

#[cfg(not(host_model))]
pub use kernel::dispatch_current;
