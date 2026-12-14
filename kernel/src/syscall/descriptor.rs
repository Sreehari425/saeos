use super::{Context, UserMemory, abi, check_range, fd};
use crate::fs::event_fds::{
    EFD_SEMAPHORE, EPOLL_CTL_DEL, EpollInode, EventFdInode, SignalFdInode, TFD_TIMER_ABSTIME,
    TimerFdInode, flock_apply,
};
use crate::fs::file::{MAX_FDS, OpenFile, OpenFlags};
use crate::fs::{Errno, FsResult, readiness::*};
use alloc::sync::Arc;
use alloc::vec::Vec;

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
        1030 => ctx
            .files
            .dup_from_cloexec(number, value as usize)
            .map(u64::from),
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
        let mut earliest: Option<u64> = None;
        for entry in entries.as_chunks_mut::<8>().0 {
            let number = i32::from_le_bytes(entry[..4].try_into().unwrap());
            let events = i16::from_le_bytes(entry[4..6].try_into().unwrap());
            let revents = if number < 0 {
                0
            } else if let Ok(file) = ctx.files.get(number as u32) {
                if let Some(d) = file.inode.next_deadline_ns() {
                    earliest = Some(earliest.map_or(d, |cur| cur.min(d)));
                }
                file.inode.poll_events() & (events | POLLERR | POLLHUP)
            } else {
                POLLNVAL
            };
            entry[6..8].copy_from_slice(&revents.to_le_bytes());
            ready += u64::from(revents != 0);
        }
        (ready, earliest)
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
            let (ready, fd_deadline) = scan();
            if ready != 0 || timeout_ms == 0 {
                ControlFlow::Break(Ok(ready))
            } else if crate::scheduler::signal_pending() {
                ControlFlow::Break(Err(Errno::EINTR))
            } else if deadline.is_some_and(|end| ctx.process.monotonic_ns() >= end) {
                ControlFlow::Break(Ok(0))
            } else {
                let wake_at = match (deadline, fd_deadline) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                ControlFlow::Continue(wake_at)
            }
        })?
    };
    #[cfg(host_model)]
    let ready = {
        let (ready, _) = scan();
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

pub(super) fn readv<M: UserMemory>(
    ctx: &Context<'_, M>,
    fd_num: u64,
    iov_ptr: u64,
    iovcnt: u64,
) -> FsResult<u64> {
    if iovcnt > 1024 {
        return Err(Errno::EINVAL);
    }
    let number = fd(fd_num)?;
    let mut total = 0u64;
    for index in 0..iovcnt {
        let mut entry = [0u8; 16];
        let addr = iov_ptr.checked_add(index * 16).ok_or(Errno::EFAULT)?;
        ctx.memory.read(addr, &mut entry)?;
        let base = u64::from_le_bytes(entry[..8].try_into().unwrap());
        let len = u64::from_le_bytes(entry[8..].try_into().unwrap()) as usize;
        if len == 0 {
            continue;
        }
        let chunk = len.min(super::MAX_TRANSFER);
        let mut buf = alloc::vec![0u8; chunk];
        let n = match ctx.vfs.read(ctx.files, number, &mut buf) {
            Ok(n) => n,
            Err(_) if total > 0 => return Ok(total),
            Err(e) => return Err(e),
        };
        if n == 0 {
            break;
        }
        ctx.memory.write(base, &buf[..n])?;
        total += n as u64;
        if n < len {
            break;
        }
    }
    Ok(total)
}

pub(super) fn writev<M: UserMemory>(
    ctx: &Context<'_, M>,
    fd_num: u64,
    iov_ptr: u64,
    iovcnt: u64,
) -> FsResult<u64> {
    if iovcnt > 1024 {
        return Err(Errno::EINVAL);
    }
    let number = fd(fd_num)?;
    let mut total = 0u64;
    for index in 0..iovcnt {
        let mut entry = [0u8; 16];
        let addr = iov_ptr.checked_add(index * 16).ok_or(Errno::EFAULT)?;
        ctx.memory.read(addr, &mut entry)?;
        let base = u64::from_le_bytes(entry[..8].try_into().unwrap());
        let len = u64::from_le_bytes(entry[8..].try_into().unwrap()) as usize;
        if len == 0 {
            continue;
        }
        let chunk = len.min(super::MAX_TRANSFER);
        let mut buf = alloc::vec![0u8; chunk];
        ctx.memory.read(base, &mut buf)?;
        let n = match ctx.vfs.write_as(ctx.files, number, &buf, &ctx.process.credentials()) {
            Ok(n) => n,
            Err(_) if total > 0 => return Ok(total),
            Err(e) => return Err(e),
        };
        total += n as u64;
        if n < len {
            break;
        }
    }
    Ok(total)
}

pub(super) fn flock<M: UserMemory>(
    ctx: &Context<'_, M>,
    fd_num: u64,
    operation: u64,
) -> FsResult<u64> {
    let file = ctx.files.get(fd(fd_num)?)?;
    let inode_key = Arc::as_ptr(&file.inode) as *const () as usize;
    let owner_key = Arc::as_ptr(&file) as usize;
    flock_apply(inode_key, owner_key, operation as u32)?;
    Ok(0)
}

pub(super) fn epoll_create1<M: UserMemory>(ctx: &Context<'_, M>, flags: u64) -> FsResult<u64> {
    if flags & !abi::O_CLOEXEC != 0 {
        return Err(Errno::EINVAL);
    }
    let mut open = OpenFlags::READ_WRITE;
    if flags & abi::O_CLOEXEC != 0 {
        open = open | OpenFlags::CLOEXEC;
    }
    ctx.files
        .insert(OpenFile::new(EpollInode::new(), open))
        .map(u64::from)
}

pub(super) fn epoll_ctl<M: UserMemory>(
    ctx: &Context<'_, M>,
    epfd: u64,
    op: u64,
    target_fd: u64,
    event_ptr: u64,
) -> FsResult<u64> {
    let ep_file = ctx.files.get(fd(epfd)?)?;
    let epoll = ep_file
        .inode
        .as_any()
        .downcast_ref::<EpollInode>()
        .ok_or(Errno::EINVAL)?;
    let target = fd(target_fd)?;
    let target_file = ctx.files.get(target)?;
    let (events, data) = if op as u32 == EPOLL_CTL_DEL {
        (0, 0)
    } else {
        let mut raw = [0u8; 12];
        ctx.memory.read(event_ptr, &mut raw)?;
        (
            u32::from_le_bytes(raw[0..4].try_into().unwrap()),
            u64::from_le_bytes(raw[4..12].try_into().unwrap()),
        )
    };
    epoll.ctl(op as u32, target, &target_file, events, data)?;
    Ok(0)
}

pub(super) fn epoll_wait<M: UserMemory>(
    ctx: &Context<'_, M>,
    epfd: u64,
    events_ptr: u64,
    maxevents: i32,
    timeout_ms: i32,
) -> FsResult<u64> {
    if maxevents <= 0 || maxevents > 1024 {
        return Err(Errno::EINVAL);
    }
    let maxevents = maxevents as usize;
    check_range(events_ptr, maxevents * 12)?;
    let ep_file = ctx.files.get(fd(epfd)?)?;
    let epoll = ep_file
        .inode
        .as_any()
        .downcast_ref::<EpollInode>()
        .ok_or(Errno::EINVAL)?;
    let mut ready = Vec::new();
    #[cfg(not(host_model))]
    {
        use core::ops::ControlFlow;
        let deadline = (timeout_ms >= 0).then(|| {
            ctx.process
                .monotonic_ns()
                .saturating_add(timeout_ms as u64 * 1_000_000)
        });
        crate::scheduler::wait_io(|| {
            ready.clear();
            let fd_deadline = epoll.scan(&mut ready, maxevents);
            if !ready.is_empty() || timeout_ms == 0 {
                ControlFlow::Break(Ok(()))
            } else if crate::scheduler::signal_pending() {
                ControlFlow::Break(Err(Errno::EINTR))
            } else if deadline.is_some_and(|end| ctx.process.monotonic_ns() >= end) {
                ControlFlow::Break(Ok(()))
            } else {
                let wake_at = match (deadline, fd_deadline) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                ControlFlow::Continue(wake_at)
            }
        })?;
    }
    #[cfg(host_model)]
    {
        let _ = epoll.scan(&mut ready, maxevents);
        if ready.is_empty() && timeout_ms > 0 {
            ctx.process.sleep_until_ns(
                ctx.process
                    .monotonic_ns()
                    .saturating_add(timeout_ms as u64 * 1_000_000),
            );
            let _ = epoll.scan(&mut ready, maxevents);
        }
    }
    let mut out = Vec::with_capacity(ready.len() * 12);
    for (ev, data) in &ready {
        out.extend_from_slice(&ev.to_le_bytes());
        out.extend_from_slice(&data.to_le_bytes());
    }
    if !out.is_empty() {
        ctx.memory.write(events_ptr, &out)?;
    }
    Ok(ready.len() as u64)
}

pub(super) fn epoll_pwait<M: UserMemory>(
    ctx: &Context<'_, M>,
    args: [u64; 6],
) -> FsResult<u64> {
    let [epfd, events_ptr, maxevents, timeout_ms, sigmask_ptr, sigsetsize] = args;
    let saved_mask = if sigmask_ptr != 0 {
        if sigsetsize != 8 {
            return Err(Errno::EINVAL);
        }
        let mut mask_bytes = [0u8; 8];
        ctx.memory.read(sigmask_ptr, &mut mask_bytes)?;
        let old = ctx.process.signal_mask();
        ctx.process.set_signal_mask(u64::from_le_bytes(mask_bytes));
        Some(old)
    } else {
        None
    };
    let res = epoll_wait(ctx, epfd, events_ptr, maxevents as i32, timeout_ms as i32);
    if let Some(old) = saved_mask {
        ctx.process.set_signal_mask(old);
    }
    res
}

pub(super) fn timerfd_create<M: UserMemory>(
    ctx: &Context<'_, M>,
    clockid: u64,
    flags: u64,
) -> FsResult<u64> {
    if !matches!(
        clockid,
        super::time::CLOCK_REALTIME | super::time::CLOCK_MONOTONIC | super::time::CLOCK_BOOTTIME
    ) {
        return Err(Errno::EINVAL);
    }
    if flags & !(abi::O_NONBLOCK | abi::O_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let mut open = OpenFlags::READ;
    if flags & abi::O_NONBLOCK != 0 {
        open = open | OpenFlags::NONBLOCK;
    }
    if flags & abi::O_CLOEXEC != 0 {
        open = open | OpenFlags::CLOEXEC;
    }
    ctx.files
        .insert(OpenFile::new(TimerFdInode::new(clockid), open))
        .map(u64::from)
}

pub(super) fn timerfd_settime<M: UserMemory>(
    ctx: &Context<'_, M>,
    tfd: u64,
    flags: u64,
    new_ptr: u64,
    old_ptr: u64,
) -> FsResult<u64> {
    if flags & !TFD_TIMER_ABSTIME != 0 {
        return Err(Errno::EINVAL);
    }
    let file = ctx.files.get(fd(tfd)?)?;
    let timer = file
        .inode
        .as_any()
        .downcast_ref::<TimerFdInode>()
        .ok_or(Errno::EINVAL)?;
    let mut buf = [0u8; 32];
    ctx.memory.read(new_ptr, &mut buf)?;
    let interval_ns = super::time::decode_timespec(buf[0..16].try_into().unwrap())?;
    let value_ns = super::time::decode_timespec(buf[16..32].try_into().unwrap())?;
    let now_ns = ctx.process.monotonic_ns();
    // If CLOCK_REALTIME with ABSTIME, convert to monotonic deadline.
    let (abstime, adj_value) = if flags & TFD_TIMER_ABSTIME != 0
        && timer.clock_id() == super::time::CLOCK_REALTIME
        && value_ns != 0
    {
        let rt_now = ctx.process.realtime_ns().unwrap_or(now_ns);
        (false, value_ns.saturating_sub(rt_now))
    } else {
        (flags & TFD_TIMER_ABSTIME != 0, value_ns)
    };
    let (old_interval, old_remaining) = timer.settime(now_ns, abstime, adj_value, interval_ns);
    if old_ptr != 0 {
        let mut old = [0u8; 32];
        old[0..16].copy_from_slice(&super::time::encode_timespec(old_interval));
        old[16..32].copy_from_slice(&super::time::encode_timespec(old_remaining));
        ctx.memory.write(old_ptr, &old)?;
    }
    Ok(0)
}

pub(super) fn timerfd_gettime<M: UserMemory>(
    ctx: &Context<'_, M>,
    tfd: u64,
    curr_ptr: u64,
) -> FsResult<u64> {
    let file = ctx.files.get(fd(tfd)?)?;
    let timer = file
        .inode
        .as_any()
        .downcast_ref::<TimerFdInode>()
        .ok_or(Errno::EINVAL)?;
    let (interval, remaining) = timer.gettime(ctx.process.monotonic_ns());
    let mut out = [0u8; 32];
    out[0..16].copy_from_slice(&super::time::encode_timespec(interval));
    out[16..32].copy_from_slice(&super::time::encode_timespec(remaining));
    ctx.memory.write(curr_ptr, &out)?;
    Ok(0)
}

pub(super) fn eventfd2<M: UserMemory>(
    ctx: &Context<'_, M>,
    initval: u64,
    flags: u64,
) -> FsResult<u64> {
    if flags & !(EFD_SEMAPHORE | abi::O_NONBLOCK | abi::O_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let mut open = OpenFlags::READ_WRITE;
    if flags & abi::O_NONBLOCK != 0 {
        open = open | OpenFlags::NONBLOCK;
    }
    if flags & abi::O_CLOEXEC != 0 {
        open = open | OpenFlags::CLOEXEC;
    }
    let semaphore = flags & EFD_SEMAPHORE != 0;
    ctx.files
        .insert(OpenFile::new(
            EventFdInode::new(initval as u32 as u64, semaphore),
            open,
        ))
        .map(u64::from)
}

pub(super) fn signalfd4<M: UserMemory>(
    ctx: &Context<'_, M>,
    ufd: i32,
    mask_ptr: u64,
    sizemask: u64,
    flags: u64,
) -> FsResult<u64> {
    if sizemask != 8 || flags & !(abi::O_NONBLOCK | abi::O_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let mut mask_bytes = [0u8; 8];
    ctx.memory.read(mask_ptr, &mut mask_bytes)?;
    let mask = u64::from_le_bytes(mask_bytes);
    if ufd == -1 {
        let mut open = OpenFlags::READ;
        if flags & abi::O_NONBLOCK != 0 {
            open = open | OpenFlags::NONBLOCK;
        }
        if flags & abi::O_CLOEXEC != 0 {
            open = open | OpenFlags::CLOEXEC;
        }
        ctx.files
            .insert(OpenFile::new(SignalFdInode::new(mask), open))
            .map(u64::from)
    } else {
        let file = ctx.files.get(fd(ufd as u64)?)?;
        let sfd = file
            .inode
            .as_any()
            .downcast_ref::<SignalFdInode>()
            .ok_or(Errno::EINVAL)?;
        sfd.set_mask(mask);
        Ok(ufd as u64)
    }
}
