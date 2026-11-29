//! Translate the supported RFC 4254 terminal modes to the SaeOS PTY ABI.
use crate::wire::Reader;
use libsaeos::{Errno, Result, tty};

pub struct Settings<'a> {
    pub term: &'a str,
    size: tty::WindowSize,
    modes: &'a [u8],
}

pub fn size(reader: &mut Reader<'_>) -> Option<tty::WindowSize> {
    let columns = u16::try_from(reader.number()?).ok()?;
    let rows = u16::try_from(reader.number()?).ok()?;
    let x_pixels = u16::try_from(reader.number()?).ok()?;
    let y_pixels = u16::try_from(reader.number()?).ok()?;
    Some(tty::WindowSize {
        columns,
        rows,
        x_pixels,
        y_pixels,
    })
}

impl<'a> Settings<'a> {
    pub fn parse(bytes: &'a [u8]) -> Option<Self> {
        let mut reader = Reader::new(bytes);
        let term = core::str::from_utf8(reader.string(64)?).ok()?;
        if term.is_empty()
            || !term.bytes().all(|value| {
                value.is_ascii_alphanumeric() || matches!(value, b'_' | b'-' | b'.' | b'+')
            })
        {
            return None;
        }
        let mut size = size(&mut reader)?;
        if size.columns == 0 {
            size.columns = 80;
        }
        if size.rows == 0 {
            size.rows = 25;
        }
        let modes = reader.string(1024)?;
        reader.end()?;
        walk_modes(modes, |_, _| {})?;
        Some(Self { term, size, modes })
    }

    pub fn apply(&self, fd: u32) -> Result<()> {
        let mut mode = tty::Termios::get(fd)?;
        let mut local = mode.local_flags();
        let mut input = mode.input_flags();
        let mut output = mode.output_flags();
        walk_modes(self.modes, |opcode, value| match opcode {
            1 => mode = mode.with_control(tty::VINTR, value as u8),
            3 => mode = mode.with_control(tty::VERASE, value as u8),
            4 => mode = mode.with_control(tty::VKILL, value as u8),
            5 => mode = mode.with_control(tty::VEOF, value as u8),
            13 => mode = mode.with_control(tty::VWERASE, value as u8),
            34 => set(&mut input, tty::INLCR, value),
            35 => set(&mut input, tty::IGNCR, value),
            36 => set(&mut input, tty::ICRNL, value),
            50 => set(&mut local, tty::ISIG, value),
            51 => set(&mut local, tty::ICANON, value),
            53 => set(&mut local, tty::ECHO, value),
            54 => set(&mut local, tty::ECHOE, value),
            55 => set(&mut local, tty::ECHOK, value),
            70 => set(&mut output, tty::OPOST, value),
            72 => set(&mut output, tty::ONLCR, value),
            _ => {}
        })
        .ok_or(Errno::EINVAL)?;
        mode.with_local_flags(local)
            .with_input_flags(input)
            .with_output_flags(output)
            .set_flushing(fd)?;
        tty::set_window_size(fd, self.size)
    }
}

fn set(flags: &mut u32, bit: u32, set: u32) {
    if set != 0 {
        *flags |= bit;
    } else {
        *flags &= !bit;
    }
}

fn walk_modes(bytes: &[u8], mut visit: impl FnMut(u8, u32)) -> Option<()> {
    if bytes.is_empty() {
        return Some(());
    }
    let mut reader = Reader::new(bytes);
    loop {
        match reader.byte()? {
            0 => return reader.end(),
            160..=255 => return Some(()),
            opcode => {
                let value = reader.number()?;
                if matches!(opcode, 1 | 3 | 4 | 5 | 13) && value > 255 {
                    return None;
                }
                visit(opcode, value);
            }
        }
    }
}
