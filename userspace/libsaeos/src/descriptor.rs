//! Descriptor flags and readiness for multiplexing streams.

use crate::{Result, errno::check, raw};

pub const O_NONBLOCK: u32 = crate::c_types::O_NONBLOCK as u32;
pub const O_CLOEXEC: u32 = crate::c_types::O_CLOEXEC as u32;
pub const POLLIN: i16 = 0x001;
pub const POLLPRI: i16 = 0x002;
pub const POLLOUT: i16 = 0x004;
pub const POLLERR: i16 = 0x008;
pub const POLLHUP: i16 = 0x010;
pub const POLLNVAL: i16 = 0x020;
pub const POLLRDHUP: i16 = 0x2000;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

impl PollFd {
    pub const fn new(fd: i32, events: i16) -> Self {
        Self {
            fd,
            events,
            revents: 0,
        }
    }
}

/// Create a pipe and return its read and write descriptors.
pub fn pipe(flags: u32) -> Result<[u32; 2]> {
    let mut ends = [0u32; 2];
    check(unsafe { raw::syscall3(raw::nr::PIPE2, ends.as_mut_ptr() as u64, flags.into(), 0) })?;
    Ok(ends)
}

pub fn poll(entries: &mut [PollFd], timeout_ms: i32) -> Result<usize> {
    check(unsafe {
        raw::syscall3(
            raw::nr::POLL,
            entries.as_mut_ptr() as u64,
            entries.len() as u64,
            timeout_ms as u64,
        )
    })
    .map(|count| count as usize)
}

fn fcntl(fd: u32, command: u64, value: u32) -> Result<u32> {
    check(unsafe { raw::syscall3(raw::nr::FCNTL, fd.into(), command, value.into()) })
        .map(|flags| flags as u32)
}

pub fn close_on_exec(fd: u32) -> Result<bool> {
    fcntl(fd, 1, 0).map(|flags| flags & 1 != 0)
}

pub fn set_close_on_exec(fd: u32, enabled: bool) -> Result<()> {
    fcntl(fd, 2, enabled.into()).map(|_| ())
}

pub fn status_flags(fd: u32) -> Result<u32> {
    fcntl(fd, 3, 0)
}

pub fn set_nonblocking(fd: u32, enabled: bool) -> Result<()> {
    let mut flags = status_flags(fd)? & !O_NONBLOCK;
    if enabled {
        flags |= O_NONBLOCK;
    }
    fcntl(fd, 4, flags).map(|_| ())
}
