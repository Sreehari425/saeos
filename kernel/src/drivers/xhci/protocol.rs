//! USB descriptors and boot keyboard input, shared with the host tests.

use super::super::keymap;

pub(super) const CONFIGURATION: u8 = 2;
pub(super) const CONFIG_HEADER: usize = 9;

pub(super) fn configuration_size(header: &[u8]) -> Option<usize> {
    let [9, CONFIGURATION, lo, hi, ..] = header else {
        return None;
    };
    let size = u16::from_le_bytes([*lo, *hi]) as usize;
    (header.len() >= CONFIG_HEADER && size >= CONFIG_HEADER).then_some(size)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Interface {
    pub configuration: u8,
    pub number: u8,
    pub endpoint: u8,
    pub packet_size: u8,
    pub interval: u8,
}

pub(super) fn keyboard(config: &[u8], low_speed: bool) -> Option<Interface> {
    let size = configuration_size(config)?;
    let configuration = *config.get(5)?;
    if configuration == 0 {
        return None;
    }
    let mut descriptors = config.get(CONFIG_HEADER..size)?;
    let mut interface = None;
    let mut keyboard = None;
    while !descriptors.is_empty() {
        let length = *descriptors.first()? as usize;
        if length < 2 {
            return None;
        }
        let (descriptor, remaining) = descriptors.split_at_checked(length)?;
        descriptors = remaining;
        match descriptor {
            // Select alternate setting zero, class HID, subclass Boot, protocol Keyboard.
            [_, 4, number, 0, _, 3, 1, 1, _, ..] => interface = Some(*number),
            [_, 4, ..] => interface = None,
            [_, 5, address, attributes, packet, 0, interval, ..]
                if address & 0xf0 == 0x80
                    && address & 0x0f != 0
                    && attributes & 3 == 3
                    && (8..=if low_speed { 8 } else { 64 }).contains(packet)
                    && *interval != 0 =>
            {
                if keyboard.is_none()
                    && let Some(number) = interface
                {
                    keyboard = Some(Interface {
                        configuration,
                        number,
                        endpoint: address & 0xf,
                        packet_size: *packet,
                        // xHCI stores the service interval as log2(microframes).
                        interval: interval.ilog2() as u8 + 3,
                    });
                }
            }
            _ => {}
        }
    }
    keyboard
}

// HID usages 0x04..=0x38 mapped to the shared US layout's Set 1 indices.
const HID_TO_SET1: [u8; 53] = [
    0x1e, 0x30, 0x2e, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19,
    0x10, 0x13, 0x1f, 0x14, 0x16, 0x2f, 0x11, 0x2d, 0x15, 0x2c, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
    0x08, 0x09, 0x0a, 0x0b, 0x1c, 0x01, 0x0e, 0x0f, 0x39, 0x0c, 0x0d, 0x1a, 0x1b, 0x2b, 0, 0x27,
    0x28, 0x29, 0x33, 0x34, 0x35,
];
const CAPS_LOCK: u8 = 0x39;

#[derive(Default)]
pub(super) struct Keys {
    pressed: [u8; 6],
    caps_lock: bool,
}

impl Keys {
    pub fn report(&mut self, report: &[u8], mut emit: impl FnMut(u8)) {
        let [modifiers, 0, keys @ ..] = report else {
            return;
        };
        let Ok(keys) = <[u8; 6]>::try_from(keys) else {
            return;
        };
        if keys.iter().any(|key| (1..=3).contains(key)) {
            return;
        }
        if keys.contains(&CAPS_LOCK) && !self.pressed.contains(&CAPS_LOCK) {
            self.caps_lock = !self.caps_lock;
        }
        let shift = modifiers & 0x22 != 0;
        let control = modifiers & 0x11 != 0;
        for (index, &key) in keys.iter().enumerate() {
            if self.pressed.contains(&key) || keys[..index].contains(&key) {
                continue;
            }
            if let Some(&scancode) = HID_TO_SET1.get(usize::from(key.wrapping_sub(4)))
                && let Some(byte) = keymap::translate(scancode, shift, self.caps_lock, control)
            {
                emit(byte);
            }
        }
        self.pressed = keys;
    }
}

/// The next descriptor and its ownership bit. Producer rings reserve the last
/// slot for a Link TRB. Event rings use the whole segment.
pub(super) struct Cursor {
    pub index: usize,
    pub cycle: bool,
    end: usize,
}

impl Cursor {
    pub const fn new(end: usize) -> Self {
        Self {
            index: 0,
            cycle: true,
            end,
        }
    }

    /// Return the old cycle when crossing the ring boundary.
    pub fn advance(&mut self) -> Option<bool> {
        self.index += 1;
        if self.index == self.end {
            self.index = 0;
            self.cycle = !self.cycle;
            return Some(!self.cycle);
        }
        None
    }
}
