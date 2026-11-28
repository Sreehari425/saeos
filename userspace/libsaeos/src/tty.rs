//! Console terminal settings and the login supervisor's renewal operation.

use crate::errno::{Result, check};
use crate::raw;

const TCGETS: u64 = 0x5401;
const TCSETSF: u64 = 0x5404;
const SAEOS_CONSOLE_RENEW: u64 = 0x5341_4501;
const ECHO: u32 = 0o10;

/// Linux x86-64 kernel termios layout.
#[derive(Clone, Copy)]
pub struct Termios([u8; 36]);

impl Termios {
    pub fn get(fd: u32) -> Result<Self> {
        let mut bytes = [0; 36];
        check(raw::ioctl(fd, TCGETS, bytes.as_mut_ptr() as u64))?;
        Ok(Self(bytes))
    }

    pub fn with_echo(mut self, enabled: bool) -> Self {
        let local_flags = u32::from_le_bytes(self.0[12..16].try_into().unwrap());
        let local_flags = if enabled {
            local_flags | ECHO
        } else {
            local_flags & !ECHO
        };
        self.0[12..16].copy_from_slice(&local_flags.to_le_bytes());
        self
    }

    pub fn set_flushing(&self, fd: u32) -> Result<()> {
        check(raw::ioctl(fd, TCSETSF, self.0.as_ptr() as u64)).map(|_| ())
    }
}

/// Reset the console and retire old handles. Only root PID 1 may do this.
pub fn renew_console(fd: u32) -> Result<()> {
    check(raw::ioctl(fd, SAEOS_CONSOLE_RENEW, 0)).map(|_| ())
}
