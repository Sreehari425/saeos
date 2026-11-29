use crate::stream::{self, Bytes, Frame};
use libsaeos::{Errno, Result};

pub const KEX_BEGIN: u8 = 1;
pub const KEX_FINISH: u8 = 2;
pub const AUTH_KEY: u8 = 3;
pub const AUTH_PASSWORD: u8 = 4;
pub const START_SHELL: u8 = 5;
pub const SHELL_STATUS: u8 = 6;

const MAX: usize = 9 * 1024;

#[derive(Default)]
pub struct Receive {
    frame: Frame,
    total: usize,
}

impl Receive {
    pub fn receive(&mut self, fd: u32) -> Result<Option<Bytes>> {
        if self.total == 0 {
            if !self.frame.fill(fd, 4)? {
                return Ok(None);
            }
            let length = u32::from_be_bytes(self.frame.header()) as usize;
            if !(1..=MAX).contains(&length) {
                return Err(Errno::EINVAL);
            }
            self.total = 4 + length;
        }
        if !self.frame.fill(fd, self.total)? {
            return Ok(None);
        }
        self.total = 0;
        Ok(Some(self.frame.take()))
    }
}

/// Send one request and wait for its reply. The worker never pipelines broker
/// requests. The broker uses nonblocking receive and bounded reply buffers.
pub fn call(request: u32, reply: u32, message: &[u8], deadline: u64) -> Result<Bytes> {
    let length = u32::try_from(message.len()).map_err(|_| Errno::EINVAL)?;
    if message.is_empty() || message.len() > MAX {
        return Err(Errno::EINVAL);
    }
    stream::write_until(request, &length.to_be_bytes(), deadline)?;
    stream::write_until(request, message, deadline)?;
    let mut length = [0; 4];
    stream::read_until(reply, &mut length, deadline)?;
    let length = u32::from_be_bytes(length) as usize;
    if !(1..=MAX).contains(&length) {
        return Err(Errno::EINVAL);
    }
    let mut response = Bytes(alloc::vec![0; length]);
    stream::read_until(reply, &mut response.0, deadline)?;
    Ok(response)
}

pub struct Send {
    data: Bytes,
    cursor: usize,
}

impl Send {
    pub fn new(payload: Bytes) -> Self {
        let mut frame = Vec::with_capacity(4 + payload.0.len());
        frame.extend_from_slice(&(payload.0.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload.0);
        Self {
            data: Bytes(frame),
            cursor: 0,
        }
    }

    pub fn flush(&mut self, fd: u32) -> Result<bool> {
        while self.cursor < self.data.0.len() {
            match stream::write(fd, &self.data.0[self.cursor..]) {
                Ok(0) => return Err(Errno::EPIPE),
                Ok(count) => self.cursor += count,
                Err(Errno::EINTR) => continue,
                Err(Errno::EAGAIN) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }
}

use alloc::vec::Vec;
