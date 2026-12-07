//! USB boot HID descriptors and keyboard input, shared with the host tests.

#[cfg_attr(not(host_model), cfg(feature = "usb-keyboard"))]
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
pub(super) enum Kind {
    Keyboard,
    Mouse,
}

impl Kind {
    #[cfg(not(host_model))]
    pub fn name(self) -> &'static str {
        match self {
            Self::Keyboard => "keyboard",
            Self::Mouse => "mouse",
        }
    }

    pub fn report_size(self) -> u8 {
        match self {
            Self::Keyboard => 8,
            Self::Mouse => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Interface {
    pub kind: Kind,
    pub configuration: u8,
    pub number: u8,
    pub endpoint: u8,
    pub packet_size: u8,
    pub interval: u8,
}

pub(super) fn interfaces(
    config: &[u8],
    low_speed: bool,
    enabled: impl Fn(Kind) -> bool,
) -> Option<[Option<Interface>; 2]> {
    let size = configuration_size(config)?;
    let configuration = *config.get(5)?;
    if configuration == 0 {
        return None;
    }
    let mut descriptors = config.get(CONFIG_HEADER..size)?;
    let mut interface = None;
    let mut found = [None; 2];
    while !descriptors.is_empty() {
        let length = *descriptors.first()? as usize;
        if length < 2 {
            return None;
        }
        let (descriptor, remaining) = descriptors.split_at_checked(length)?;
        descriptors = remaining;
        match descriptor {
            [_, 4, number, 0, _, 3, 1, protocol @ 1..=2, _, ..] => {
                let kind = if *protocol == 1 {
                    Kind::Keyboard
                } else {
                    Kind::Mouse
                };
                interface = enabled(kind).then_some((*number, kind));
            }
            [_, 4, ..] => interface = None,
            [_, 5, address, attributes, packet, 0, interval, ..]
                if address & 0xf0 == 0x80
                    && address & 0x0f != 0
                    && attributes & 3 == 3
                    && *interval != 0 =>
            {
                if let Some((number, kind)) = interface
                    && (kind.report_size()..=if low_speed { 8 } else { 64 }).contains(packet)
                {
                    found[kind as usize].get_or_insert(Interface {
                        kind,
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
    Some(found)
}

// HID usages 0x04..=0x38 mapped to the shared US layout's Set 1 indices.
#[cfg_attr(not(host_model), cfg(feature = "usb-keyboard"))]
const HID_TO_SET1: [u8; 53] = [
    0x1e, 0x30, 0x2e, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19,
    0x10, 0x13, 0x1f, 0x14, 0x16, 0x2f, 0x11, 0x2d, 0x15, 0x2c, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
    0x08, 0x09, 0x0a, 0x0b, 0x1c, 0x01, 0x0e, 0x0f, 0x39, 0x0c, 0x0d, 0x1a, 0x1b, 0x2b, 0, 0x27,
    0x28, 0x29, 0x33, 0x34, 0x35,
];
#[cfg_attr(not(host_model), cfg(feature = "usb-keyboard"))]
const CAPS_LOCK: u8 = 0x39;

#[cfg_attr(not(host_model), cfg(feature = "usb-keyboard"))]
#[derive(Default)]
pub(super) struct Keys {
    pressed: [u8; 6],
    caps_lock: bool,
    modifiers: u8,
}

#[cfg_attr(not(host_model), cfg(feature = "usb-keyboard"))]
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
        #[cfg(not(host_model))]
        let captured = {
            let mut captured = false;
            let special = [0x1d, 0x2a, 0x38, 0x15b, 0x11d, 0x36, 0x138, 0x15c];
            for (index, code) in special.into_iter().enumerate() {
                let bit = 1 << index;
                if (*modifiers ^ self.modifiers) & bit != 0 {
                    captured |= crate::drivers::seat::key(code, *modifiers & bit != 0);
                }
            }
            let code = |key: u8| match key {
                0x3a..=0x43 => Some(u16::from(key - 0x3a + 0x3b)),
                0x44..=0x45 => Some(u16::from(key - 0x44 + 0x57)),
                0x39 => Some(0x3a),
                0x49 => Some(0x152),
                0x4a => Some(0x147),
                0x4b => Some(0x149),
                0x4c => Some(0x153),
                0x4d => Some(0x14f),
                0x4e => Some(0x151),
                0x4f => Some(0x14d),
                0x50 => Some(0x14b),
                0x51 => Some(0x150),
                0x52 => Some(0x148),
                _ => HID_TO_SET1
                    .get(usize::from(key.wrapping_sub(4)))
                    .copied()
                    .filter(|&code| code != 0)
                    .map(u16::from),
            };
            for &key in &self.pressed {
                if !keys.contains(&key)
                    && let Some(code) = code(key)
                {
                    captured |= crate::drivers::seat::key(code, false);
                }
            }
            for (index, &key) in keys.iter().enumerate() {
                if !self.pressed.contains(&key)
                    && !keys[..index].contains(&key)
                    && let Some(code) = code(key)
                {
                    captured |= crate::drivers::seat::key(code, true);
                }
            }
            captured
        };
        #[cfg(host_model)]
        let captured = false;
        self.modifiers = *modifiers;
        if keys.contains(&CAPS_LOCK) && !self.pressed.contains(&CAPS_LOCK) {
            self.caps_lock = !self.caps_lock;
        }
        let shift = modifiers & 0x22 != 0;
        let control = modifiers & 0x11 != 0;
        for (index, &key) in keys.iter().enumerate() {
            if captured || self.pressed.contains(&key) || keys[..index].contains(&key) {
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
