use super::{Context, UserMemory, abi, check_range, fd};
use crate::fs::file::{MAX_FDS, OpenFlags};
use crate::fs::{Errno, FsResult, readiness::*};

pub(super) fn pipe2<M: UserMemory>(
    ctx: &Context<'_, M>,
    pointer: u64,
    flags: u64,
) -> FsResult<u64> {
    if flags & !(abi::O_NONBLOCK | abi::O_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    check_range(pointer, 8)?;
    let mut open_flags = OpenFlags::NONE;
    if flags & abi::O_NONBLOCK != 0 {
        open_flags = open_flags | OpenFlags::NONBLOCK;
    }
    if flags & abi::O_CLOEXEC != 0 {
        open_flags = open_flags | OpenFlags::CLOEXEC;
    }
    let credentials = ctx.process.credentials();
    let ends = crate::fs::pipe::open(
        open_flags,
        crate::fs::credentials::Permissions::new(credentials.uid, credentials.gid, 0o600),
    )?;
    let [read, write] = ctx.files.insert_pair(ends)?;
    let mut bytes = [0; 8];
    bytes[..4].copy_from_slice(&read.to_le_bytes());
    bytes[4..].copy_from_slice(&write.to_le_bytes());
    if let Err(error) = ctx.memory.write(pointer, &bytes) {
        let _ = ctx.files.remove(read);
        let _ = ctx.files.remove(write);
        return Err(error);
    }
    Ok(0)
}

pub(super) fn fcntl<M: UserMemory>(
    ctx: &Context<'_, M>,
    number: u64,
    command: u64,
    value: u64,
) -> FsResult<u64> {
    let number = fd(number)?;
    match command {
        1 => ctx.files.close_on_exec(number).map(u64::from),
        2 => ctx
            .files
            .set_close_on_exec(number, value & 1 != 0)
            .map(|()| 0),
        3 => {
            let file = ctx.files.get(number)?;
            let mut flags = if file.flags.contains(OpenFlags::READ_WRITE) {
                abi::O_RDWR
            } else if file.flags.contains(OpenFlags::WRITE) {
                abi::O_WRONLY
            } else {
                abi::O_RDONLY
            };
            if file.flags.contains(OpenFlags::APPEND) {
                flags |= abi::O_APPEND;
            }
            if file.flags.contains(OpenFlags::DIRECTORY) {
                flags |= abi::O_DIRECTORY;
            }
            if file.nonblocking() {
                flags |= abi::O_NONBLOCK;
            }
            Ok(flags)
        }
        4 => {
            let file = ctx.files.get(number)?;
            if (value & abi::O_APPEND != 0) != file.flags.contains(OpenFlags::APPEND) {
                return Err(Errno::EOPNOTSUPP);
            }
            file.set_nonblocking(value & abi::O_NONBLOCK != 0)?;
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}

pub(super) fn poll<M: UserMemory>(
    ctx: &Context<'_, M>,
    pointer: u64,
    count: u64,
    timeout_ms: i32,
) -> FsResult<u64> {
    if count > MAX_FDS as u64 {
        return Err(Errno::EINVAL);
    }
    let mut entries = alloc::vec![0u8; count as usize * 8];
    if !entries.is_empty() {
        check_range(pointer, entries.len())?;
        ctx.memory.read(pointer, &mut entries)?;
    }
    let mut scan = || {
        let mut ready = 0;
        for entry in entries.as_chunks_mut::<8>().0 {
            let number = i32::from_le_bytes(entry[..4].try_into().unwrap());
            let events = i16::from_le_bytes(entry[4..6].try_into().unwrap());
            let revents = if number < 0 {
                0
            } else if let Ok(file) = ctx.files.get(number as u32) {
                file.inode.poll_events() & (events | POLLERR | POLLHUP)
            } else {
                POLLNVAL
            };
            entry[6..8].copy_from_slice(&revents.to_le_bytes());
            ready += u64::from(revents != 0);
        }
        ready
    };
    #[cfg(not(host_model))]
    let ready = {
        use core::ops::ControlFlow;
        let deadline = (timeout_ms >= 0).then(|| {
            ctx.process
                .monotonic_ns()
                .saturating_add(timeout_ms as u64 * 1_000_000)
        });
        crate::scheduler::wait_io(|| {
            let ready = scan();
            if ready != 0 || timeout_ms == 0 {
                ControlFlow::Break(Ok(ready))
            } else if crate::scheduler::signal_pending() {
                ControlFlow::Break(Err(Errno::EINTR))
            } else if deadline.is_some_and(|end| ctx.process.monotonic_ns() >= end) {
                ControlFlow::Break(Ok(0))
            } else {
                ControlFlow::Continue(deadline)
            }
        })?
    };
    #[cfg(host_model)]
    let ready = {
        let ready = scan();
        if ready == 0 && timeout_ms > 0 {
            ctx.process.sleep_until_ns(
                ctx.process
                    .monotonic_ns()
                    .saturating_add(timeout_ms as u64 * 1_000_000),
            );
        }
        ready
    };
    if !entries.is_empty() {
        ctx.memory.write(pointer, &entries)?;
    }
    Ok(ready)
}
