//! PTY termios settings and noncanonical read deadlines.

#[cfg(not(host_model))]
use crate::drivers::tty::CanonicalControls;
use crate::fs::{Errno, FsResult};
use crate::syscall::abi::{TERMIOS_SIZE, terminal_termios};
#[cfg(host_model)]
use crate::tty::CanonicalControls;

const INLCR: u32 = 0o100;
const IGNCR: u32 = 0o200;
const ICRNL: u32 = 0o400;
const OPOST: u32 = 0o1;
const ONLCR: u32 = 0o4;
const ISIG: u32 = 0o1;
const ICANON: u32 = 0o2;
const ECHO: u32 = 0o10;
const ECHOE: u32 = 0o20;
const ECHOK: u32 = 0o40;

#[derive(Clone, Copy)]
pub(super) struct Settings {
    input: u32,
    output: u32,
    local: u32,
    chars: [u8; 19],
}

impl Settings {
    pub(super) fn default_pty() -> Self {
        let mut bytes = terminal_termios(true);
        bytes[12] |= ISIG as u8;
        Self::decode(bytes).expect("valid default PTY settings")
    }

    pub(super) fn encode(self) -> [u8; TERMIOS_SIZE] {
        let mut bytes = terminal_termios(true);
        bytes[0..4].copy_from_slice(&self.input.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.output.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.local.to_le_bytes());
        bytes[17..].copy_from_slice(&self.chars);
        bytes
    }

    pub(super) fn decode(bytes: [u8; TERMIOS_SIZE]) -> FsResult<Self> {
        let settings = Self {
            input: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            output: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            local: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            chars: bytes[17..].try_into().unwrap(),
        };
        let defaults = terminal_termios(true);
        if settings.input & !(INLCR | IGNCR | ICRNL) != 0
            || settings.output & !(OPOST | ONLCR) != 0
            || settings.local & !(ISIG | ICANON | ECHO | ECHOE | ECHOK) != 0
            || bytes[8..12] != defaults[8..12]
            || bytes[16] != 0
        {
            return Err(Errno::EINVAL);
        }
        Ok(settings)
    }

    pub(super) fn canonical(self) -> bool {
        self.local & ICANON != 0
    }
    pub(super) fn echo(self) -> bool {
        self.local & ECHO != 0
    }
    pub(super) fn with_echo(mut self, enabled: bool) -> Self {
        self.local &= !ECHO;
        if enabled {
            self.local |= ECHO;
        }
        self
    }

    pub(super) fn newline_mapping(self) -> bool {
        self.output & (OPOST | ONLCR) == OPOST | ONLCR
    }
    pub(super) fn interrupts(self, byte: u8) -> bool {
        self.local & ISIG != 0 && self.chars[0] != 0 && byte == self.chars[0]
    }

    pub(super) fn map_input(self, byte: u8) -> Option<u8> {
        match byte {
            b'\r' if self.input & IGNCR != 0 => None,
            b'\r' if self.input & ICRNL != 0 => Some(b'\n'),
            b'\n' if self.input & INLCR != 0 => Some(b'\r'),
            _ => Some(byte),
        }
    }

    pub(super) fn editing(self) -> CanonicalControls {
        CanonicalControls {
            erase: self.chars[2],
            kill: self.chars[3],
            eof: self.chars[4],
            word_erase: self.chars[14],
            visual_erase: self.local & ECHOE != 0,
            visual_kill: self.local & ECHOK != 0,
        }
    }

    pub(super) fn read_timing(self) -> (usize, u64) {
        (
            usize::from(self.chars[6]),
            u64::from(self.chars[5]) * 100_000_000,
        )
    }
}

pub(super) struct ReadTimer {
    started: u64,
    minimum: usize,
    interval: u64,
    pub deadline: Option<u64>,
}

impl ReadTimer {
    pub(super) fn new(started: u64, limit: usize, (minimum, interval): (usize, u64)) -> Self {
        Self {
            started,
            minimum: minimum.min(limit),
            interval,
            deadline: (minimum == 0 && interval != 0).then(|| started.saturating_add(interval)),
        }
    }

    pub(super) fn accepts(&self, arrived: u64) -> bool {
        self.deadline.is_none_or(|deadline| arrived <= deadline)
    }

    pub(super) fn received(&mut self, arrived: u64) {
        if self.minimum != 0 && self.interval != 0 {
            self.deadline = Some(arrived.max(self.started).saturating_add(self.interval));
        }
    }

    pub(super) fn complete(&self, now: u64, count: usize) -> bool {
        count >= self.minimum.max(1)
            || (self.minimum == 0 && self.interval == 0)
            || self.deadline.is_some_and(|deadline| now >= deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noncanonical_read_deadlines() {
        let immediate = ReadTimer::new(10, 5, (0, 0));
        assert!(immediate.complete(10, 0));

        let minimum = ReadTimer::new(10, 2, (3, 0));
        assert!(!minimum.complete(u64::MAX, 1));
        assert!(minimum.complete(10, 2));

        let initial = ReadTimer::new(10, 5, (0, 100));
        assert_eq!(initial.deadline, Some(110));
        assert!(initial.complete(30, 1));
        assert!(!initial.complete(109, 0));
        assert!(!initial.accepts(111));
        assert!(initial.complete(110, 0));

        let mut between = ReadTimer::new(10, 5, (3, 100));
        assert_eq!(between.deadline, None);
        between.received(9);
        assert_eq!(between.deadline, Some(110));
        assert!(between.accepts(90));
        between.received(90);
        assert!(!between.complete(110, 2));
        assert!(between.complete(110, 3));
        assert!(between.complete(190, 2));
        assert!(!between.accepts(191));
    }
}
