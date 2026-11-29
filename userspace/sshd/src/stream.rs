use crate::crypto;
use alloc::vec::Vec;
use libsaeos::descriptor::{self, POLLIN, POLLOUT, PollFd};
use libsaeos::errno::check;
use libsaeos::{Errno, Result, raw, time};

pub struct Fd(pub u32);

impl Drop for Fd {
    fn drop(&mut self) {
        raw::close(self.0);
    }
}

#[derive(Default)]
pub struct Bytes(pub Vec<u8>);

impl Drop for Bytes {
    fn drop(&mut self) {
        crypto::wipe(&mut self.0);
    }
}

pub fn read(fd: u32, buffer: &mut [u8]) -> Result<usize> {
    check(raw::read(fd, buffer)).map(|count| count as usize)
}

pub fn write(fd: u32, data: &[u8]) -> Result<usize> {
    check(raw::write(fd, data)).map(|count| count as usize)
}

pub fn wait(fd: u32, events: i16, deadline: u64) -> Result<()> {
    loop {
        let left = deadline.saturating_sub(time::now());
        if left == 0 {
            return Err(Errno::ETIMEDOUT);
        }
        let timeout = left.div_ceil(1_000_000).min(i32::MAX as u64) as i32;
        match descriptor::poll(&mut [PollFd::new(fd as i32, events)], timeout) {
            Ok(0) | Err(Errno::EINTR) => continue,
            Ok(_) => return Ok(()),
            Err(error) => return Err(error),
        }
    }
}

pub fn write_until(fd: u32, mut bytes: &[u8], deadline: u64) -> Result<()> {
    while !bytes.is_empty() {
        match write(fd, bytes) {
            Ok(0) => return Err(Errno::EIO),
            Ok(count) => bytes = &bytes[count..],
            Err(Errno::EINTR) => continue,
            Err(Errno::EAGAIN) => wait(fd, POLLOUT, deadline)?,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub fn read_until(fd: u32, mut bytes: &mut [u8], deadline: u64) -> Result<()> {
    while !bytes.is_empty() {
        match read(fd, bytes) {
            Ok(0) => return Err(Errno::EPIPE),
            Ok(count) => bytes = &mut bytes[count..],
            Err(Errno::EINTR) => continue,
            Err(Errno::EAGAIN) => wait(fd, POLLIN, deadline)?,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Fill one bounded frame without consuming bytes belonging to the next.
#[derive(Default)]
pub struct Frame {
    bytes: Bytes,
    used: usize,
}

impl Frame {
    pub fn fill(&mut self, fd: u32, length: usize) -> Result<bool> {
        self.bytes.0.resize(length, 0);
        while self.used < length {
            match read(fd, &mut self.bytes.0[self.used..]) {
                Ok(0) => return Err(Errno::EPIPE),
                Ok(count) => self.used += count,
                Err(Errno::EINTR) => continue,
                Err(Errno::EAGAIN) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }

    pub fn header(&self) -> [u8; 4] {
        self.bytes.0[..4].try_into().unwrap()
    }

    pub fn take(&mut self) -> Bytes {
        self.used = 0;
        core::mem::take(&mut self.bytes)
    }
}
