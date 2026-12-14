//! Host tests for the Linux-VT keymap (`kernel/src/drivers/keymap.rs`).

use crate::keymap::{KeyModes, Modifiers, translate};

#[test]
fn arrows_navigation_and_decckm() {
    let plain = Modifiers::default();
    let normal = KeyModes::default();
    let app = KeyModes {
        app_cursor: true,
        app_keypad: false,
    };

    assert_eq!(
        translate(0x148, plain, normal).unwrap().as_slice(),
        b"\x1b[A"
    );
    assert_eq!(
        translate(0x150, plain, normal).unwrap().as_slice(),
        b"\x1b[B"
    );
    assert_eq!(
        translate(0x14D, plain, normal).unwrap().as_slice(),
        b"\x1b[C"
    );
    assert_eq!(
        translate(0x14B, plain, normal).unwrap().as_slice(),
        b"\x1b[D"
    );

    assert_eq!(translate(0x148, plain, app).unwrap().as_slice(), b"\x1bOA");
    assert_eq!(translate(0x150, plain, app).unwrap().as_slice(), b"\x1bOB");

    // Ctrl+Left / Ctrl+Right emit xterm CSI 1;5D / 1;5C.
    let ctrl = Modifiers {
        ctrl: true,
        ..plain
    };
    assert_eq!(
        translate(0x14B, ctrl, normal).unwrap().as_slice(),
        b"\x1b[1;5D"
    );
    assert_eq!(
        translate(0x14D, ctrl, normal).unwrap().as_slice(),
        b"\x1b[1;5C"
    );

    // Home, Insert, Delete, End, PageUp, PageDown.
    assert_eq!(
        translate(0x147, plain, normal).unwrap().as_slice(),
        b"\x1b[1~"
    );
    assert_eq!(
        translate(0x152, plain, normal).unwrap().as_slice(),
        b"\x1b[2~"
    );
    assert_eq!(
        translate(0x153, plain, normal).unwrap().as_slice(),
        b"\x1b[3~"
    );
    assert_eq!(
        translate(0x14F, plain, normal).unwrap().as_slice(),
        b"\x1b[4~"
    );
    assert_eq!(
        translate(0x149, plain, normal).unwrap().as_slice(),
        b"\x1b[5~"
    );
    assert_eq!(
        translate(0x151, plain, normal).unwrap().as_slice(),
        b"\x1b[6~"
    );
}

#[test]
fn function_keys_alt_ctrl_and_numpad() {
    let plain = Modifiers::default();
    let normal = KeyModes::default();

    // TERM=linux F1..F12
    assert_eq!(
        translate(0x3B, plain, normal).unwrap().as_slice(),
        b"\x1b[[A"
    );
    assert_eq!(
        translate(0x3F, plain, normal).unwrap().as_slice(),
        b"\x1b[[E"
    );
    assert_eq!(
        translate(0x40, plain, normal).unwrap().as_slice(),
        b"\x1b[17~"
    );
    assert_eq!(
        translate(0x58, plain, normal).unwrap().as_slice(),
        b"\x1b[24~"
    );

    // Alt+b -> ESC b; Shift+Tab -> ESC [ Z.
    let alt = Modifiers { alt: true, ..plain };
    let shift = Modifiers {
        shift: true,
        ..plain
    };
    assert_eq!(translate(0x30, alt, normal).unwrap().as_slice(), b"\x1bb");
    assert_eq!(
        translate(0x0F, shift, normal).unwrap().as_slice(),
        b"\x1b[Z"
    );

    // Enter -> CR, Backspace -> DEL, Ctrl+Backspace -> BS, Ctrl+\ -> 0x1c (SIGQUIT).
    let ctrl = Modifiers {
        ctrl: true,
        ..plain
    };
    assert_eq!(translate(0x1C, plain, normal).unwrap().as_slice(), b"\r");
    assert_eq!(translate(0x0E, plain, normal).unwrap().as_slice(), b"\x7f");
    assert_eq!(translate(0x0E, ctrl, normal).unwrap().as_slice(), b"\x08");
    assert_eq!(translate(0x2B, ctrl, normal).unwrap().as_slice(), b"\x1c");
    assert_eq!(translate(0x39, ctrl, normal).unwrap().as_slice(), b"\x00");

    // Numpad 8: '8' with NumLock on, Up arrow with NumLock off.
    let numlock = Modifiers {
        num_lock: true,
        ..plain
    };
    assert_eq!(translate(0x48, numlock, normal).unwrap().as_slice(), b"8");
    assert_eq!(
        translate(0x48, plain, normal).unwrap().as_slice(),
        b"\x1b[A"
    );
}
