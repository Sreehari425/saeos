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
        0 => ctx.files.dup_from(number, value as usize).map(u64::from),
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
            let status = file.status_flags();
            if status.contains(OpenFlags::APPEND) {
                flags |= abi::O_APPEND;
            }
            if file.flags.contains(OpenFlags::DIRECTORY) {
                flags |= abi::O_DIRECTORY;
            }
            if status.contains(OpenFlags::NONBLOCK) {
                flags |= abi::O_NONBLOCK;
            }
            Ok(flags)
        }
        4 => {
            let file = ctx.files.get(number)?;
            file.set_status_flags(value & abi::O_NONBLOCK != 0, value & abi::O_APPEND != 0)?;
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

/// x86-64 pselect6: descriptor bitsets plus an optional (mask, length)
/// argument. The temporary signal mask stays in effect through user-return
/// signal selection. The original mask is saved in the signal frame.
#[cfg(not(host_model))]
pub(super) fn pselect<M: UserMemory>(
    ctx: &Context<'_, M>,
    [count, read_fds, write_fds, except_fds, timeout, signal]: [u64; 6],
) -> FsResult<u64> {
    use core::ops::ControlFlow;

    const FD_SETSIZE: usize = 1024;
    const SET_BYTES: usize = FD_SETSIZE / 8;
    if count > FD_SETSIZE as u64 {
        return Err(Errno::EINVAL);
    }
    let count = count as usize;
    let bytes = count.div_ceil(64) * 8;
    let pointers = [read_fds, write_fds, except_fds];
    let mut interest = [[0u8; SET_BYTES]; 3];
    for (pointer, set) in pointers.into_iter().zip(&mut interest) {
        if pointer != 0 && bytes != 0 {
            ctx.memory.read(pointer, &mut set[..bytes])?;
        }
    }
    let deadline = if timeout == 0 {
        None
    } else {
        let mut timespec = [0; 16];
        ctx.memory.read(timeout, &mut timespec)?;
        let seconds = u64::from_le_bytes(timespec[..8].try_into().unwrap());
        let nanos = u64::from_le_bytes(timespec[8..].try_into().unwrap());
        if seconds > i64::MAX as u64 || nanos >= 1_000_000_000 {
            return Err(Errno::EINVAL);
        }
        Some(
            ctx.process
                .monotonic_ns()
                .saturating_add(seconds.saturating_mul(1_000_000_000).saturating_add(nanos)),
        )
    };
    if signal != 0 {
        let mut argument = [0; 16];
        ctx.memory.read(signal, &mut argument)?;
        let mask_pointer = u64::from_le_bytes(argument[..8].try_into().unwrap());
        if mask_pointer != 0 {
            if u64::from_le_bytes(argument[8..].try_into().unwrap()) != 8 {
                return Err(Errno::EINVAL);
            }
            let mut mask = [0; 8];
            ctx.memory.read(mask_pointer, &mut mask)?;
            crate::scheduler::set_wait_signal_mask(u64::from_le_bytes(mask));
        }
    }
    let mut ready_sets = [[0u8; SET_BYTES]; 3];
    let ready = crate::scheduler::wait_io(|| {
        let mut ready = 0;
        ready_sets.fill([0; SET_BYTES]);
        for descriptor in 0..count {
            let byte = descriptor / 8;
            let bit = 1u8 << (descriptor % 8);
            if interest.iter().all(|set| set[byte] & bit == 0) {
                continue;
            }
            let file = match ctx.files.get(descriptor as u32) {
                Ok(file) => file,
                Err(error) => return ControlFlow::Break(Err(error)),
            };
            let events = file.inode.poll_events();
            for (index, mask) in [POLLIN | POLLHUP | POLLERR, POLLOUT | POLLERR, POLLPRI]
                .into_iter()
                .enumerate()
            {
                if interest[index][byte] & bit != 0 && events & mask != 0 {
                    ready_sets[index][byte] |= bit;
                    ready += 1;
                }
            }
        }
        if ready != 0 {
            ControlFlow::Break(Ok(ready))
        } else if crate::scheduler::signal_pending() {
            ControlFlow::Break(Err(Errno::EINTR))
        } else if deadline.is_some_and(|end| ctx.process.monotonic_ns() >= end) {
            ControlFlow::Break(Ok(0))
        } else {
            ControlFlow::Continue(deadline)
        }
    })?;
    for (pointer, set) in pointers.into_iter().zip(&ready_sets) {
        if pointer != 0 && bytes != 0 {
            ctx.memory.write(pointer, &set[..bytes])?;
        }
    }
    Ok(ready)
}
