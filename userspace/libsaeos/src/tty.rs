//! Terminal settings, controlling terminals, and pseudoterminal allocation.

use crate::errno::{Result, check};
use crate::raw;

const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSF: u64 = 0x5404;
const TIOCSCTTY: u64 = 0x540e;
const TIOCGPGRP: u64 = 0x540f;
const TIOCSPGRP: u64 = 0x5410;
const TIOCOUTQ: u64 = 0x5411;
const TIOCGWINSZ: u64 = 0x5413;
const TIOCSWINSZ: u64 = 0x5414;
const FIONREAD: u64 = 0x541b;
const TIOCNOTTY: u64 = 0x5422;
const TIOCGSID: u64 = 0x5429;
const TIOCGPTN: u64 = 0x8004_5430;
const TIOCSPTLCK: u64 = 0x4004_5431;
const VT_GETSTATE: u64 = 0x5603;
const VT_ACTIVATE: u64 = 0x5606;
const VT_WAITACTIVE: u64 = 0x5607;
const SAEOS_CONSOLE_RENEW: u64 = 0x5341_4501;
const SAEOS_TTY_INDEX: u64 = 0x5341_4502;
pub const ECHO: u32 = 0o10;
pub const ISIG: u32 = 0o1;
pub const ICANON: u32 = 0o2;
pub const ECHOE: u32 = 0o20;
pub const ECHOK: u32 = 0o40;
pub const ECHONL: u32 = 0o100;
pub const NOFLSH: u32 = 0o200;
pub const TOSTOP: u32 = 0o400;
pub const ECHOCTL: u32 = 0o1000;
pub const ECHOKE: u32 = 0o4000;
pub const IEXTEN: u32 = 0o100000;
pub const INLCR: u32 = 0o100;
pub const IGNCR: u32 = 0o200;
pub const ICRNL: u32 = 0o400;
pub const IXON: u32 = 0o2000;
pub const IXANY: u32 = 0o4000;
pub const OPOST: u32 = 0o1;
pub const ONLCR: u32 = 0o4;
pub const OCRNL: u32 = 0o10;
pub const XTABS: u32 = 0o14000;

pub const VINTR: usize = 0;
pub const VQUIT: usize = 1;
pub const VERASE: usize = 2;
pub const VKILL: usize = 3;
pub const VEOF: usize = 4;
pub const VTIME: usize = 5;
pub const VMIN: usize = 6;
pub const VSTART: usize = 8;
pub const VSTOP: usize = 9;
pub const VSUSP: usize = 10;
pub const VEOL: usize = 11;
pub const VREPRINT: usize = 12;
pub const VWERASE: usize = 14;
pub const VLNEXT: usize = 15;
pub const VEOL2: usize = 16;

/// Linux x86-64 kernel termios layout.
#[derive(Clone, Copy)]
pub struct Termios([u8; 36]);

impl Termios {
    pub fn get(fd: u32) -> Result<Self> {
        let mut bytes = [0; 36];
        check(raw::ioctl(fd, TCGETS, bytes.as_mut_ptr() as u64))?;
        Ok(Self(bytes))
    }

    pub fn input_flags(&self) -> u32 {
        u32::from_le_bytes(self.0[0..4].try_into().unwrap())
    }

    pub fn output_flags(&self) -> u32 {
        u32::from_le_bytes(self.0[4..8].try_into().unwrap())
    }

    pub fn local_flags(&self) -> u32 {
        u32::from_le_bytes(self.0[12..16].try_into().unwrap())
    }

    pub fn with_local_flags(mut self, flags: u32) -> Self {
        self.0[12..16].copy_from_slice(&flags.to_le_bytes());
        self
    }

    pub fn with_input_flags(mut self, flags: u32) -> Self {
        self.0[0..4].copy_from_slice(&flags.to_le_bytes());
        self
    }

    pub fn with_output_flags(mut self, flags: u32) -> Self {
        self.0[4..8].copy_from_slice(&flags.to_le_bytes());
        self
    }

    pub fn with_control(mut self, index: usize, value: u8) -> Self {
        self.0[17..][index] = value;
        self
    }

    pub fn with_echo(self, enabled: bool) -> Self {
        let flags = if enabled {
            self.local_flags() | ECHO
        } else {
            self.local_flags() & !ECHO
        };
        self.with_local_flags(flags)
    }

    pub fn with_read_timing(self, minimum: u8, deciseconds: u8) -> Self {
        self.with_control(VMIN, minimum)
            .with_control(VTIME, deciseconds)
    }

    pub fn raw(self) -> Self {
        self.with_input_flags(0)
            .with_output_flags(0)
            .with_local_flags(0)
            .with_read_timing(1, 0)
    }

    pub fn set(&self, fd: u32) -> Result<()> {
        check(raw::ioctl(fd, TCSETS, self.0.as_ptr() as u64)).map(|_| ())
    }

    pub fn set_flushing(&self, fd: u32) -> Result<()> {
        check(raw::ioctl(fd, TCSETSF, self.0.as_ptr() as u64)).map(|_| ())
    }
}

/// Linux x86-64 terminal window size. Both endpoints of a PTY share it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowSize {
    pub rows: u16,
    pub columns: u16,
    pub x_pixels: u16,
    pub y_pixels: u16,
}

pub fn window_size(fd: u32) -> Result<WindowSize> {
    let mut size = WindowSize::default();
    check(raw::ioctl(
        fd,
        TIOCGWINSZ,
        (&mut size as *mut WindowSize) as u64,
    ))?;
    Ok(size)
}

pub fn set_window_size(fd: u32, size: WindowSize) -> Result<()> {
    check(raw::ioctl(
        fd,
        TIOCSWINSZ,
        (&size as *const WindowSize) as u64,
    ))
    .map(|_| ())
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
    open_pty_master_with(0)
}

pub fn open_pty_master_with(flags: u32) -> Result<u32> {
    check(raw::open(b"/dev/ptmx\0", raw::O_RDWR | u64::from(flags))).map(|fd| fd as u32)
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

pub fn in_queue_bytes(fd: u32) -> Result<i32> {
    let mut count = 0i32;
    check(raw::ioctl(fd, FIONREAD, (&mut count as *mut i32) as u64))?;
    Ok(count)
}

pub fn out_queue_bytes(fd: u32) -> Result<i32> {
    let mut count = 0i32;
    check(raw::ioctl(fd, TIOCOUTQ, (&mut count as *mut i32) as u64))?;
    Ok(count)
}

pub fn detach_controlling(fd: u32) -> Result<()> {
    check(raw::ioctl(fd, TIOCNOTTY, 0)).map(|_| ())
}

pub fn session_id(fd: u32) -> Result<i32> {
    let mut sid = 0i32;
    check(raw::ioctl(fd, TIOCGSID, (&mut sid as *mut i32) as u64))?;
    Ok(sid)
}

pub fn tty_device_id(fd: u32) -> Result<u32> {
    let mut id = 0u32;
    check(raw::ioctl(
        fd,
        SAEOS_TTY_INDEX,
        (&mut id as *mut u32) as u64,
    ))?;
    Ok(id)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VtStat {
    pub v_active: u16,
    pub v_signal: u16,
    pub v_state: u16,
}

pub fn vt_get_state(fd: u32) -> Result<VtStat> {
    let mut state = VtStat::default();
    check(raw::ioctl(
        fd,
        VT_GETSTATE,
        (&mut state as *mut VtStat) as u64,
    ))?;
    Ok(state)
}

pub fn vt_activate(fd: u32, vt: u16) -> Result<()> {
    check(raw::ioctl(fd, VT_ACTIVATE, u64::from(vt))).map(|_| ())
}

pub fn vt_wait_active(fd: u32, vt: u16) -> Result<()> {
    check(raw::ioctl(fd, VT_WAITACTIVE, u64::from(vt))).map(|_| ())
}
