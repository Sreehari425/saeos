//! Relative mouse packets normalized to screen coordinates.

pub const LEFT: u8 = 1;
pub const MIDDLE: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Motion {
    pub dx: i16,
    pub dy: i16,
    pub buttons: u8,
}

#[cfg_attr(not(host_model), cfg(feature = "usb-mouse"))]
pub fn usb(report: &[u8]) -> Option<Motion> {
    let [buttons, x, y, ..] = *report else {
        return None;
    };
    Some(Motion {
        dx: i16::from(x as i8),
        dy: i16::from(y as i8),
        buttons: buttons & 7,
    })
}

#[derive(Default)]
pub struct Ps2 {
    packet: [u8; 3],
    length: usize,
}

impl Ps2 {
    pub fn feed(&mut self, byte: u8) -> Option<Motion> {
        if self.length == 0 && byte & 8 == 0 {
            return None;
        }
        self.packet[self.length] = byte;
        self.length += 1;
        if self.length != 3 {
            return None;
        }
        self.length = 0;
        let [flags, x, y] = self.packet;
        let axis = |byte, sign, overflow| {
            if flags & overflow != 0 {
                0
            } else {
                i16::from(byte) - if flags & sign != 0 { 256 } else { 0 }
            }
        };
        Some(Motion {
            dx: axis(x, 0x10, 0x40),
            dy: -axis(y, 0x20, 0x80),
            buttons: flags & 7,
        })
    }
}

#[derive(Default)]
pub struct Microsoft {
    packet: [u8; 3],
    length: usize,
}

impl Microsoft {
    pub fn feed(&mut self, byte: u8) -> Option<Motion> {
        if byte & 0x40 != 0 {
            self.packet[0] = byte;
            self.length = 1;
            return None;
        }
        if self.length == 0 {
            return None;
        }
        self.packet[self.length] = byte;
        self.length += 1;
        if self.length != 3 {
            return None;
        }
        self.length = 0;
        let [flags, x, y] = self.packet;
        Some(Motion {
            dx: i16::from(((flags & 3) << 6 | x & 0x3f) as i8),
            dy: i16::from(((flags & 0x0c) << 4 | y & 0x3f) as i8),
            // The two-button Microsoft mouse uses right-click for paste.
            buttons: ((flags >> 5) & LEFT) | ((flags >> 2) & MIDDLE),
        })
    }
}
