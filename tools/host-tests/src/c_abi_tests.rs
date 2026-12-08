//! Kernel ↔ `libsaeos` C ABI parity tests.
//!
//! Together with `#[c_api]` + `mkheaders` (`libsaeos == generated C headers`)
//! and `mkheaders --verify-archive` (`generated C headers == libc.a`), these
//! tests prove the kernel's actual syscall encoders and constants agree
//! byte-for-byte with the userspace C SDK types in `c_types.rs` and `errno.rs`.

use crate::fs::credentials::Permissions;
use crate::fs::{DirEntry, Errno, InodeKind, OpenFlags, Stat as KernelStat, Whence};
use crate::process::signals;
use crate::syscall::abi;
use crate::syscall::time as ktime;
use crate::user_c_types as c;
use std::collections::BTreeMap;

#[test]
fn encode_stat_matches_c_stat_layout() {
    assert_eq!(core::mem::size_of::<c::Stat>(), abi::STAT_SIZE);

    let cases = [
        (InodeKind::File, c::S_IFREG),
        (InodeKind::Directory, c::S_IFDIR),
        (InodeKind::CharDevice, c::S_IFCHR),
        (InodeKind::Socket, c::S_IFSOCK),
        (InodeKind::Pipe, c::S_IFIFO),
    ];

    for (kind, expected_type_bits) in cases {
        let kstat = KernelStat {
            ino: 0x1234_5678_9abc_def0,
            fs_id: 0x42,
            kind,
            size: 123_456,
            nlink: 7,
            mtime_ns: 1_700_000_000_u64 * 1_000_000_000 + 987_654_321,
            permissions: Permissions {
                uid: 1000,
                gid: 2000,
                mode: 0o755,
            },
        };

        let bytes = abi::encode_stat(&kstat);
        // SAFETY: `c::Stat` is `#[repr(C)]` of plain integer fields and
        // `size_of::<c::Stat>() == abi::STAT_SIZE == 144`.
        let decoded: c::Stat = unsafe { core::ptr::read_unaligned(bytes.as_ptr().cast()) };

        assert_eq!(decoded.st_dev, kstat.fs_id);
        assert_eq!(decoded.st_ino, kstat.ino);
        assert_eq!(decoded.st_nlink, u64::from(kstat.nlink));
        assert_eq!(decoded.st_mode & c::S_IFMT, expected_type_bits);
        assert_eq!(decoded.st_mode & 0o7777, 0o755);
        assert_eq!(decoded.st_uid, kstat.permissions.uid);
        assert_eq!(decoded.st_gid, kstat.permissions.gid);
        assert_eq!(decoded.st_size, kstat.size as c::off_t);
        assert_eq!(decoded.st_blksize, 4096);
        assert_eq!(decoded.st_blocks, kstat.size.div_ceil(512) as c::blkcnt_t);
        assert_eq!(decoded.st_mtim.tv_sec, 1_700_000_000);
        assert_eq!(decoded.st_mtim.tv_nsec, 987_654_321);
    }
}

#[test]
fn encode_dirent_types_match_c_dt_constants() {
    let cases = [
        (InodeKind::File, c::DT_REG),
        (InodeKind::Directory, c::DT_DIR),
        (InodeKind::CharDevice, c::DT_CHR),
        (InodeKind::Socket, c::DT_SOCK),
        (InodeKind::Pipe, c::DT_FIFO),
    ];

    for (kind, expected_dt) in cases {
        let mut buf = Vec::new();
        let entry = DirEntry {
            name: "sample".into(),
            ino: 99,
            kind,
        };
        abi::encode_dirent(&mut buf, &entry, 128);
        assert_eq!(buf[18], expected_dt, "d_type mismatch for {kind:?}");
    }
}

#[test]
fn open_flags_and_whence_match_kernel_abi() {
    assert_eq!(c::O_ACCMODE as u64, abi::O_ACCMODE);
    assert_eq!(c::O_RDONLY as u64, abi::O_RDONLY);
    assert_eq!(c::O_WRONLY as u64, abi::O_WRONLY);
    assert_eq!(c::O_RDWR as u64, abi::O_RDWR);
    assert_eq!(c::O_CREAT as u64, abi::O_CREAT);
    assert_eq!(c::O_EXCL as u64, abi::O_EXCL);
    assert_eq!(c::O_TRUNC as u64, abi::O_TRUNC);
    assert_eq!(c::O_APPEND as u64, abi::O_APPEND);
    assert_eq!(c::O_NONBLOCK as u64, abi::O_NONBLOCK);
    assert_eq!(c::O_CLOEXEC as u64, abi::O_CLOEXEC);
    assert_eq!(c::O_DIRECTORY as u64, abi::O_DIRECTORY);

    let combined = (c::O_RDWR
        | c::O_CREAT
        | c::O_EXCL
        | c::O_TRUNC
        | c::O_APPEND
        | c::O_NONBLOCK
        | c::O_CLOEXEC
        | c::O_DIRECTORY) as u64;
    let decoded = abi::open_flags(combined).expect("all C O_* flags decode");
    assert_eq!(
        decoded,
        OpenFlags::READ_WRITE
            | OpenFlags::CREATE
            | OpenFlags::EXCL
            | OpenFlags::TRUNC
            | OpenFlags::APPEND
            | OpenFlags::NONBLOCK
            | OpenFlags::CLOEXEC
            | OpenFlags::DIRECTORY
    );

    assert_eq!(abi::whence(c::SEEK_SET as u64), Ok(Whence::Set));
    assert_eq!(abi::whence(c::SEEK_CUR as u64), Ok(Whence::Current));
    assert_eq!(abi::whence(c::SEEK_END as u64), Ok(Whence::End));
}

#[test]
fn signals_clocks_and_wait_status_match_kernel_abi() {
    assert_eq!(c::SIGHUP, signals::SIGHUP);
    assert_eq!(c::SIGINT, signals::SIGINT);
    assert_eq!(c::SIGQUIT, signals::SIGQUIT);
    assert_eq!(c::SIGKILL, signals::SIGKILL);
    assert_eq!(c::SIGUSR1, signals::SIGUSR1);
    assert_eq!(c::SIGPIPE, signals::SIGPIPE);
    assert_eq!(c::SIGTERM, signals::SIGTERM);
    assert_eq!(c::SIGCHLD, signals::SIGCHLD);
    assert_eq!(c::SIGWINCH, signals::SIGWINCH);
    assert_eq!(c::SA_RESTART as u64, signals::SA_RESTART);

    assert_eq!(c::CLOCK_REALTIME as u64, ktime::CLOCK_REALTIME);
    assert_eq!(c::CLOCK_MONOTONIC as u64, ktime::CLOCK_MONOTONIC);

    // Verify `sys/wait.h` macro bit layout against `abi::exit_status_word`.
    let normal = abi::exit_status_word(42);
    assert_eq!(normal & 127, 0); // WIFEXITED
    assert_eq!((normal >> 8) & 255, 42); // WEXITSTATUS

    let signaled = abi::exit_status_word(-c::SIGTERM);
    assert_ne!(signaled & 127, 0); // WIFSIGNALED
    assert_eq!(signaled & 127, c::SIGTERM); // WTERMSIG
}

#[test]
fn errno_values_match_kernel_errno() {
    // Parse `pub const E*: Self = Self(N);` from userspace/libsaeos/src/errno.rs
    // at compile time so this test runs cleanly under Miri too.
    const USER_ERRNO_SRC: &str = include_str!("../../../userspace/libsaeos/src/errno.rs");
    let mut user_errnos = BTreeMap::new();
    for line in USER_ERRNO_SRC.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("pub const ") else {
            continue;
        };
        let Some((name, rhs)) = rest.split_once(": Self = Self(") else {
            continue;
        };
        let Some(num_str) = rhs.strip_suffix(");") else {
            continue;
        };
        let code: i32 = num_str.parse().expect("numeric Errno value");
        user_errnos.insert(name, code);
    }

    assert!(
        user_errnos.len() >= 40,
        "expected >= 40 Errno constants in libsaeos/src/errno.rs, found {}",
        user_errnos.len()
    );

    let kernel_errnos: &[Errno] = &[
        Errno::EPERM,
        Errno::ENOENT,
        Errno::ESRCH,
        Errno::EINTR,
        Errno::EIO,
        Errno::E2BIG,
        Errno::ENOEXEC,
        Errno::EBADF,
        Errno::ECHILD,
        Errno::EAGAIN,
        Errno::ENOMEM,
        Errno::EACCES,
        Errno::EFAULT,
        Errno::EBUSY,
        Errno::EEXIST,
        Errno::ENODEV,
        Errno::ENOTDIR,
        Errno::EISDIR,
        Errno::EINVAL,
        Errno::EMFILE,
        Errno::ENOTTY,
        Errno::ENOSPC,
        Errno::ESPIPE,
        Errno::EPIPE,
        Errno::ERANGE,
        Errno::ENAMETOOLONG,
        Errno::ENOSYS,
        Errno::ENOTEMPTY,
        Errno::ENOTSOCK,
        Errno::EMSGSIZE,
        Errno::EPROTONOSUPPORT,
        Errno::EOPNOTSUPP,
        Errno::EAFNOSUPPORT,
        Errno::EADDRINUSE,
        Errno::EADDRNOTAVAIL,
        Errno::ENETUNREACH,
        Errno::ECONNRESET,
        Errno::ENOBUFS,
        Errno::EISCONN,
        Errno::ENOTCONN,
        Errno::ETIMEDOUT,
        Errno::ECONNREFUSED,
        Errno::EALREADY,
        Errno::EINPROGRESS,
    ];

    for &kerr in kernel_errnos {
        let name = kerr.name();
        let Some(&ucode) = user_errnos.get(name) else {
            panic!(
                "kernel Errno::{name} ({}) missing from libsaeos/src/errno.rs",
                kerr.code()
            );
        };
        assert_eq!(
            ucode,
            kerr.code(),
            "Errno::{name} mismatch: kernel={} vs libsaeos={ucode}",
            kerr.code()
        );
    }
}
