//! US Linux-VT console keymap, indexed by Set 1 make code (bit 8 = `0xE0` extended).
//!
//! Produces `TERM=linux` escape sequences matching `infocmp linux`:
//! - Backspace (`0x0E`) -> DEL (`0x7F`); Ctrl+Backspace -> BS (`0x08`)
//! - Enter (`0x1C` / KP `0x11C`) -> CR (`0x0D`); Ctrl+Enter -> LF (`0x0A`)
//! - Arrows (`0x148`/`0x150`/`0x14D`/`0x14B`) -> `\x1b[A/B/C/D` (or `\x1bOA..D`
//!   in DECCKM application cursor mode, or `\x1b[1;{mod}A..D` with modifiers)
//! - Home/Ins/Del/End/PgUp/PgDn -> `\x1b[1~`..`\x1b[6~`
//! - F1–F5 -> `\x1b[[A`..`\x1b[[E`, F6–F12 -> `\x1b[17~`..`\x1b[24~`
//! - Alt+key -> `\x1b` prefix + key
//! - Full Ctrl combos (`^@`, `^[`, `^\`, `^]`, `^^`, `^_`) and NumLock-aware numpad.

/// Active keyboard modifier state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
}

/// Terminal input modes affecting key translation (e.g., DECCKM, DECKPAM).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyModes {
    pub app_cursor: bool,
    pub app_keypad: bool,
}

/// Stack-allocated key translation output (zero heap allocation, IRQ-safe).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyOutput {
    bytes: [u8; 8],
    len: u8,
}

impl KeyOutput {
    pub const fn byte(b: u8) -> Self {
        let mut bytes = [0; 8];
        bytes[0] = b;
        Self { bytes, len: 1 }
    }

    pub const fn from_slice(slice: &[u8]) -> Self {
        let mut bytes = [0; 8];
        let mut i = 0;
        let len = if slice.len() > 8 { 8 } else { slice.len() };
        while i < len {
            bytes[i] = slice[i];
            i += 1;
        }
        Self {
            bytes,
            len: len as u8,
        }
    }

    pub fn with_esc_prefix(self) -> Self {
        let mut bytes = [0; 8];
        bytes[0] = 0x1b;
        let copy = (self.len as usize).min(7);
        bytes[1..1 + copy].copy_from_slice(&self.bytes[..copy]);
        Self {
            bytes,
            len: (1 + copy) as u8,
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// Xterm-compatible CSI modifier parameter: `1 + shift(1) + alt(2) + ctrl(4)`.
/// Returns `0` if no modifier is held.
fn xterm_modifier(mods: Modifiers) -> u8 {
    let mut m = 0u8;
    if mods.shift {
        m |= 1;
    }
    if mods.alt {
        m |= 2;
    }
    if mods.ctrl {
        m |= 4;
    }
    if m == 0 { 0 } else { m + 1 }
}

fn cursor_key(letter: u8, mods: Modifiers, modes: KeyModes) -> KeyOutput {
    let m = xterm_modifier(mods);
    if m != 0 {
        return KeyOutput::from_slice(&[0x1b, b'[', b'1', b';', b'0' + m, letter]);
    }
    let prefix = if modes.app_cursor { b'O' } else { b'[' };
    KeyOutput::from_slice(&[0x1b, prefix, letter])
}

fn tilde_key(code: &[u8], mods: Modifiers) -> KeyOutput {
    let m = xterm_modifier(mods);
    if m == 0 {
        let mut buf = [0u8; 8];
        buf[0] = 0x1b;
        buf[1] = b'[';
        let n = code.len().min(5);
        buf[2..2 + n].copy_from_slice(&code[..n]);
        buf[2 + n] = b'~';
        KeyOutput {
            bytes: buf,
            len: (3 + n) as u8,
        }
    } else {
        let mut buf = [0u8; 8];
        buf[0] = 0x1b;
        buf[1] = b'[';
        let n = code.len().min(3);
        buf[2..2 + n].copy_from_slice(&code[..n]);
        buf[2 + n] = b';';
        buf[3 + n] = b'0' + m;
        buf[4 + n] = b'~';
        KeyOutput {
            bytes: buf,
            len: (5 + n) as u8,
        }
    }
}

/// Translate a Set 1 scancode (`code`, with `0x100` for `E0`-extended keys) into
/// terminal bytes.
pub fn translate(code: u16, mods: Modifiers, modes: KeyModes) -> Option<KeyOutput> {
    // Extended navigation & cursor keys.
    match code {
        0x148 => return Some(cursor_key(b'A', mods, modes)), // Up
        0x150 => return Some(cursor_key(b'B', mods, modes)), // Down
        0x14D => return Some(cursor_key(b'C', mods, modes)), // Right
        0x14B => return Some(cursor_key(b'D', mods, modes)), // Left
        0x147 => return Some(tilde_key(b"1", mods)),         // Home
        0x152 => return Some(tilde_key(b"2", mods)),         // Insert
        0x153 => return Some(tilde_key(b"3", mods)),         // Delete
        0x14F => return Some(tilde_key(b"4", mods)),         // End
        0x149 => return Some(tilde_key(b"5", mods)),         // PageUp
        0x151 => return Some(tilde_key(b"6", mods)),         // PageDown
        // Function keys (TERM=linux: F1-F5 = ESC [ [ A..E, F6-F12 = ESC [ 17~..24~).
        0x3B => return Some(KeyOutput::from_slice(b"\x1b[[A")), // F1
        0x3C => return Some(KeyOutput::from_slice(b"\x1b[[B")), // F2
        0x3D => return Some(KeyOutput::from_slice(b"\x1b[[C")), // F3
        0x3E => return Some(KeyOutput::from_slice(b"\x1b[[D")), // F4
        0x3F => return Some(KeyOutput::from_slice(b"\x1b[[E")), // F5
        0x40 => return Some(tilde_key(b"17", mods)),            // F6
        0x41 => return Some(tilde_key(b"18", mods)),            // F7
        0x42 => return Some(tilde_key(b"19", mods)),            // F8
        0x43 => return Some(tilde_key(b"20", mods)),            // F9
        0x44 => return Some(tilde_key(b"21", mods)),            // F10
        0x57 => return Some(tilde_key(b"23", mods)),            // F11
        0x58 => return Some(tilde_key(b"24", mods)),            // F12
        // Keypad operators and Enter.
        0x135 => return Some(KeyOutput::byte(b'/')), // KP /
        0x37 => return Some(KeyOutput::byte(b'*')),  // KP *
        0x4A => return Some(KeyOutput::byte(b'-')),  // KP -
        0x4E => return Some(KeyOutput::byte(b'+')),  // KP +
        0x11C => {
            // KP Enter
            let out = KeyOutput::byte(if mods.ctrl { b'\n' } else { b'\r' });
            return Some(if mods.alt { out.with_esc_prefix() } else { out });
        }
        // Numpad 0-9 and '.' (0x47..=0x53).
        0x47..=0x53 => {
            let numeric = mods.num_lock ^ mods.shift;
            if numeric {
                let digit = match code {
                    0x47 => b'7',
                    0x48 => b'8',
                    0x49 => b'9',
                    0x4B => b'4',
                    0x4C => b'5',
                    0x4D => b'6',
                    0x4F => b'1',
                    0x50 => b'2',
                    0x51 => b'3',
                    0x52 => b'0',
                    0x53 => b'.',
                    _ => return None,
                };
                let out = KeyOutput::byte(digit);
                return Some(if mods.alt { out.with_esc_prefix() } else { out });
            }
            let nav_mods = Modifiers {
                shift: false,
                ..mods
            };
            return Some(match code {
                0x47 => tilde_key(b"1", nav_mods),         // Home
                0x48 => cursor_key(b'A', nav_mods, modes), // Up
                0x49 => tilde_key(b"5", nav_mods),         // PageUp
                0x4B => cursor_key(b'D', nav_mods, modes), // Left
                0x4C => KeyOutput::from_slice(b"\x1b[G"),  // KP 5 (kb2)
                0x4D => cursor_key(b'C', nav_mods, modes), // Right
                0x4F => tilde_key(b"4", nav_mods),         // End
                0x50 => cursor_key(b'B', nav_mods, modes), // Down
                0x51 => tilde_key(b"6", nav_mods),         // PageDown
                0x52 => tilde_key(b"2", nav_mods),         // Insert
                0x53 => tilde_key(b"3", nav_mods),         // Delete
                _ => return None,
            });
        }
        _ => {}
    }

    if code >= 0x100 {
        return None;
    }

    let scancode = code as u8;
    // Special non-printable main keys.
    match scancode {
        0x01 => {
            let out = KeyOutput::byte(0x1b); // Esc
            return Some(if mods.alt { out.with_esc_prefix() } else { out });
        }
        0x0E => {
            // Backspace: Linux VT emits DEL (0x7f), Ctrl+Backspace emits BS (0x08).
            let out = KeyOutput::byte(if mods.ctrl { 0x08 } else { 0x7f });
            return Some(if mods.alt { out.with_esc_prefix() } else { out });
        }
        0x0F => {
            // Tab / Shift+Tab (backtab)
            if mods.shift {
                return Some(KeyOutput::from_slice(b"\x1b[Z"));
            }
            let out = KeyOutput::byte(b'\t');
            return Some(if mods.alt { out.with_esc_prefix() } else { out });
        }
        0x1C => {
            // Enter: CR (0x0d) in raw mode, translated to LF by ICRNL in canonical mode.
            let out = KeyOutput::byte(if mods.ctrl { b'\n' } else { b'\r' });
            return Some(if mods.alt { out.with_esc_prefix() } else { out });
        }
        0x39 => {
            // Space / Ctrl+Space (NUL)
            let out = KeyOutput::byte(if mods.ctrl { 0x00 } else { b' ' });
            return Some(if mods.alt { out.with_esc_prefix() } else { out });
        }
        _ => {}
    }

    let is_shifted = mods.shift ^ mods.caps_lock;
    let is_symbol_shifted = mods.shift;
    let character = match scancode {
        0x02 => {
            if is_symbol_shifted {
                b'!'
            } else {
                b'1'
            }
        }
        0x03 => {
            if is_symbol_shifted {
                b'@'
            } else {
                b'2'
            }
        }
        0x04 => {
            if is_symbol_shifted {
                b'#'
            } else {
                b'3'
            }
        }
        0x05 => {
            if is_symbol_shifted {
                b'$'
            } else {
                b'4'
            }
        }
        0x06 => {
            if is_symbol_shifted {
                b'%'
            } else {
                b'5'
            }
        }
        0x07 => {
            if is_symbol_shifted {
                b'^'
            } else {
                b'6'
            }
        }
        0x08 => {
            if is_symbol_shifted {
                b'&'
            } else {
                b'7'
            }
        }
        0x09 => {
            if is_symbol_shifted {
                b'*'
            } else {
                b'8'
            }
        }
        0x0A => {
            if is_symbol_shifted {
                b'('
            } else {
                b'9'
            }
        }
        0x0B => {
            if is_symbol_shifted {
                b')'
            } else {
                b'0'
            }
        }
        0x0C => {
            if is_symbol_shifted {
                b'_'
            } else {
                b'-'
            }
        }
        0x0D => {
            if is_symbol_shifted {
                b'+'
            } else {
                b'='
            }
        }
        0x10 => {
            if is_shifted {
                b'Q'
            } else {
                b'q'
            }
        }
        0x11 => {
            if is_shifted {
                b'W'
            } else {
                b'w'
            }
        }
        0x12 => {
            if is_shifted {
                b'E'
            } else {
                b'e'
            }
        }
        0x13 => {
            if is_shifted {
                b'R'
            } else {
                b'r'
            }
        }
        0x14 => {
            if is_shifted {
                b'T'
            } else {
                b't'
            }
        }
        0x15 => {
            if is_shifted {
                b'Y'
            } else {
                b'y'
            }
        }
        0x16 => {
            if is_shifted {
                b'U'
            } else {
                b'u'
            }
        }
        0x17 => {
            if is_shifted {
                b'I'
            } else {
                b'i'
            }
        }
        0x18 => {
            if is_shifted {
                b'O'
            } else {
                b'o'
            }
        }
        0x19 => {
            if is_shifted {
                b'P'
            } else {
                b'p'
            }
        }
        0x1A => {
            if is_symbol_shifted {
                b'{'
            } else {
                b'['
            }
        }
        0x1B => {
            if is_symbol_shifted {
                b'}'
            } else {
                b']'
            }
        }
        0x1E => {
            if is_shifted {
                b'A'
            } else {
                b'a'
            }
        }
        0x1F => {
            if is_shifted {
                b'S'
            } else {
                b's'
            }
        }
        0x20 => {
            if is_shifted {
                b'D'
            } else {
                b'd'
            }
        }
        0x21 => {
            if is_shifted {
                b'F'
            } else {
                b'f'
            }
        }
        0x22 => {
            if is_shifted {
                b'G'
            } else {
                b'g'
            }
        }
        0x23 => {
            if is_shifted {
                b'H'
            } else {
                b'h'
            }
        }
        0x24 => {
            if is_shifted {
                b'J'
            } else {
                b'j'
            }
        }
        0x25 => {
            if is_shifted {
                b'K'
            } else {
                b'k'
            }
        }
        0x26 => {
            if is_shifted {
                b'L'
            } else {
                b'l'
            }
        }
        0x27 => {
            if is_symbol_shifted {
                b':'
            } else {
                b';'
            }
        }
        0x28 => {
            if is_symbol_shifted {
                b'"'
            } else {
                b'\''
            }
        }
        0x29 => {
            if is_symbol_shifted {
                b'~'
            } else {
                b'`'
            }
        }
        0x2B => {
            if is_symbol_shifted {
                b'|'
            } else {
                b'\\'
            }
        }
        0x2C => {
            if is_shifted {
                b'Z'
            } else {
                b'z'
            }
        }
        0x2D => {
            if is_shifted {
                b'X'
            } else {
                b'x'
            }
        }
        0x2E => {
            if is_shifted {
                b'C'
            } else {
                b'c'
            }
        }
        0x2F => {
            if is_shifted {
                b'V'
            } else {
                b'v'
            }
        }
        0x30 => {
            if is_shifted {
                b'B'
            } else {
                b'b'
            }
        }
        0x31 => {
            if is_shifted {
                b'N'
            } else {
                b'n'
            }
        }
        0x32 => {
            if is_shifted {
                b'M'
            } else {
                b'm'
            }
        }
        0x33 => {
            if is_symbol_shifted {
                b'<'
            } else {
                b','
            }
        }
        0x34 => {
            if is_symbol_shifted {
                b'>'
            } else {
                b'.'
            }
        }
        0x35 => {
            if is_symbol_shifted {
                b'?'
            } else {
                b'/'
            }
        }
        _ => return None,
    };

    let byte = if mods.ctrl {
        match scancode {
            // Ctrl+@ / Ctrl+2 -> NUL
            0x03 => 0x00,
            // Ctrl+[ -> ESC
            0x1A => 0x1b,
            // Ctrl+\ -> FS (SIGQUIT)
            0x2B => 0x1c,
            // Ctrl+] -> GS
            0x1B => 0x1d,
            // Ctrl+^ / Ctrl+6 -> RS
            0x07 => 0x1e,
            // Ctrl+_ / Ctrl+- / Ctrl+/ -> US
            0x0C | 0x35 => 0x1f,
            // Ctrl+8 / Ctrl+? -> DEL
            0x09 => 0x7f,
            _ if character.is_ascii_alphabetic() => character.to_ascii_lowercase() & 0x1f,
            _ => character,
        }
    } else {
        character
    };

    let out = KeyOutput::byte(byte);
    Some(if mods.alt { out.with_esc_prefix() } else { out })
}
