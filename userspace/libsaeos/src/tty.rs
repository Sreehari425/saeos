//! Terminal settings, controlling terminals, and pseudoterminal allocation.

use crate::errno::{Result, check};
use crate::raw;

const TCGETS: u64 = 0x5401;
const TCSETSF: u64 = 0x5404;
const TIOCSCTTY: u64 = 0x540e;
const TIOCGPGRP: u64 = 0x540f;
const TIOCSPGRP: u64 = 0x5410;
const TIOCGPTN: u64 = 0x8004_5430;
const TIOCSPTLCK: u64 = 0x4004_5431;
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

pub fn attach_controlling(fd: u32) -> Result<()> {
    check(raw::ioctl(fd, TIOCSCTTY, 0)).map(|_| ())
}

pub fn foreground_group(fd: u32) -> Result<i32> {
    let mut group = 0i32;
    check(raw::ioctl(fd, TIOCGPGRP, (&mut group as *mut i32) as u64))?;
    Ok(group)
}

pub fn set_foreground_group(fd: u32, group: i32) -> Result<()> {
    check(raw::ioctl(fd, TIOCSPGRP, (&group as *const i32) as u64)).map(|_| ())
}

/// Allocate a master with a locked slave at `/dev/pts/<number>`.
pub fn open_pty_master() -> Result<u32> {
    check(raw::open(b"/dev/ptmx\0", raw::O_RDWR)).map(|fd| fd as u32)
}

pub fn pty_number(master: u32) -> Result<u32> {
    let mut number = 0u32;
    check(raw::ioctl(
        master,
        TIOCGPTN,
        (&mut number as *mut u32) as u64,
    ))?;
    Ok(number)
}

pub fn unlock_pty_slave(master: u32) -> Result<()> {
    let unlocked = 0i32;
    check(raw::ioctl(
        master,
        TIOCSPTLCK,
        (&unlocked as *const i32) as u64,
    ))
    .map(|_| ())
}
