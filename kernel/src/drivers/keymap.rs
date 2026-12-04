//! US console layout, indexed by Set 1 make code.

pub(super) fn translate(scancode: u8, shift: bool, caps_lock: bool, control: bool) -> Option<u8> {
    let is_shifted = shift ^ caps_lock;
    let is_symbol_shifted = shift;
    let character = match scancode {
        0x01 => Some('\x1b'), // Esc
        0x02 => Some(if is_symbol_shifted { '!' } else { '1' }),
        0x03 => Some(if is_symbol_shifted { '@' } else { '2' }),
        0x04 => Some(if is_symbol_shifted { '#' } else { '3' }),
        0x05 => Some(if is_symbol_shifted { '$' } else { '4' }),
        0x06 => Some(if is_symbol_shifted { '%' } else { '5' }),
        0x07 => Some(if is_symbol_shifted { '^' } else { '6' }),
        0x08 => Some(if is_symbol_shifted { '&' } else { '7' }),
        0x09 => Some(if is_symbol_shifted { '*' } else { '8' }),
        0x0A => Some(if is_symbol_shifted { '(' } else { '9' }),
        0x0B => Some(if is_symbol_shifted { ')' } else { '0' }),
        0x0C => Some(if is_symbol_shifted { '_' } else { '-' }),
        0x0D => Some(if is_symbol_shifted { '+' } else { '=' }),
        0x0E => Some('\x08'), // Backspace
        0x0F => Some('\t'),   // Tab
        0x10 => Some(if is_shifted { 'Q' } else { 'q' }),
        0x11 => Some(if is_shifted { 'W' } else { 'w' }),
        0x12 => Some(if is_shifted { 'E' } else { 'e' }),
        0x13 => Some(if is_shifted { 'R' } else { 'r' }),
        0x14 => Some(if is_shifted { 'T' } else { 't' }),
        0x15 => Some(if is_shifted { 'Y' } else { 'y' }),
        0x16 => Some(if is_shifted { 'U' } else { 'u' }),
        0x17 => Some(if is_shifted { 'I' } else { 'i' }),
        0x18 => Some(if is_shifted { 'O' } else { 'o' }),
        0x19 => Some(if is_shifted { 'P' } else { 'p' }),
        0x1A => Some(if is_symbol_shifted { '{' } else { '[' }),
        0x1B => Some(if is_symbol_shifted { '}' } else { ']' }),
        0x1C => Some('\n'), // Enter
        0x1E => Some(if is_shifted { 'A' } else { 'a' }),
        0x1F => Some(if is_shifted { 'S' } else { 's' }),
        0x20 => Some(if is_shifted { 'D' } else { 'd' }),
        0x21 => Some(if is_shifted { 'F' } else { 'f' }),
        0x22 => Some(if is_shifted { 'G' } else { 'g' }),
        0x23 => Some(if is_shifted { 'H' } else { 'h' }),
        0x24 => Some(if is_shifted { 'J' } else { 'j' }),
        0x25 => Some(if is_shifted { 'K' } else { 'k' }),
        0x26 => Some(if is_shifted { 'L' } else { 'l' }),
        0x27 => Some(if is_symbol_shifted { ':' } else { ';' }),
        0x28 => Some(if is_symbol_shifted { '"' } else { '\'' }),
        0x29 => Some(if is_symbol_shifted { '~' } else { '`' }),
        0x2B => Some(if is_symbol_shifted { '|' } else { '\\' }),
        0x2C => Some(if is_shifted { 'Z' } else { 'z' }),
        0x2D => Some(if is_shifted { 'X' } else { 'x' }),
        0x2E => Some(if is_shifted { 'C' } else { 'c' }),
        0x2F => Some(if is_shifted { 'V' } else { 'v' }),
        0x30 => Some(if is_shifted { 'B' } else { 'b' }),
        0x31 => Some(if is_shifted { 'N' } else { 'n' }),
        0x32 => Some(if is_shifted { 'M' } else { 'm' }),
        0x33 => Some(if is_symbol_shifted { '<' } else { ',' }),
        0x34 => Some(if is_symbol_shifted { '>' } else { '.' }),
        0x35 => Some(if is_symbol_shifted { '?' } else { '/' }),
        0x39 => Some(' '), // Space
        _ => None,
    }? as u8;
    Some(if control && character.is_ascii_alphabetic() {
        character.to_ascii_lowercase() & 0x1f
    } else {
        character
    })
}
