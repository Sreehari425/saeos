#[path = "../../../kernel/src/drivers/xhci/protocol.rs"]
mod protocol;

use protocol::{Cursor, Interface, Keys, Kind, configuration_size, interfaces};

fn keyboard(config: &[u8], low_speed: bool) -> Option<Interface> {
    interfaces(config, low_speed, |kind| kind == Kind::Keyboard)?[0]
}

const KEYBOARD: [u8; 25] = [
    9, 2, 25, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 1, 3, 1, 1, 0, 7, 5, 0x81, 3, 8, 0, 10,
];

#[test]
fn accepts_only_a_complete_boot_keyboard_configuration() {
    assert_eq!(configuration_size(&KEYBOARD), Some(25));
    assert_eq!(keyboard(&KEYBOARD, false).unwrap().interval, 6);
    assert!(keyboard(&KEYBOARD, true).is_some());
    for length in 0..KEYBOARD.len() {
        assert!(
            keyboard(&KEYBOARD[..length], false).is_none(),
            "length {length}"
        );
    }

    for (offset, value) in [(9, 0), (9, 1), (18, 8), (12, 1), (16, 2), (20, 1), (24, 0)] {
        let mut malformed = KEYBOARD;
        malformed[offset] = value;
        assert!(keyboard(&malformed, false).is_none(), "offset {offset}");
    }
    let mut full_speed = KEYBOARD;
    full_speed[22] = 16;
    assert!(keyboard(&full_speed, false).is_some());
    assert!(keyboard(&full_speed, true).is_none());
}

#[test]
fn ring_cycles_toggle_at_each_boundary() {
    for end in [255, 256] {
        let mut cursor = Cursor::new(end);
        for cycle in [true, false, true] {
            for index in 0..end {
                assert_eq!(cursor.index, index);
                assert_eq!(cursor.cycle, cycle);
                assert_eq!(cursor.advance(), (index + 1 == end).then_some(cycle));
            }
        }
    }
}

#[test]
fn keyboard_decodes_presses_modifiers_and_recovery_from_bad_reports() {
    let mut keyboard = Keys::default();
    let mut input = Vec::new();
    let mut report = |report: &[u8]| keyboard.report(report, |byte| input.push(byte));
    report(&[2, 0, 4, 4, 30, 0, 0, 0]); // A, !
    report(&[2, 0, 4, 0, 0, 0, 0, 0]); // Held A.
    report(&[0, 0, 1, 1, 1, 1, 1, 1]); // Rollover.
    report(&[0, 0, 4, 0, 0, 0, 0, 0]); // Still held with Shift released.
    report(&[0, 0, 0, 0, 0, 0, 0, 0]);
    report(&[0, 0, 4, 0, 0, 0, 0, 0]); // a
    report(&[0, 0, 0x39, 5, 0, 0, 0, 0]); // Caps Lock + B.
    report(&[0, 0, 0x39, 0, 0, 0, 0, 0]); // Held Caps Lock.
    report(&[0x10, 0, 6, 0, 0, 0, 0, 0]); // Right Ctrl+C.
    report(&[0, 0, 7, 0, 0, 0, 0, 0]); // D, Ctrl released.
    report(&[0, 1, 8, 0, 0, 0, 0, 0]); // Reserved byte set.
    report(&[0, 0, 8]); // Truncated.
    report(&[0, 0, 42, 40, 43, 41, 0, 0]); // Backspace (DEL), Enter (CR), Tab, Escape.
    assert_eq!(input, b"A!aB\x03D\x7f\r\t\x1b");
}

#[test]
fn keyboard_decodes_arrows_fkeys_alt_and_software_repeat() {
    use crate::keymap::KeyModes;

    let mut keyboard = Keys::default();
    let mut input = Vec::new();
    let modes = KeyModes::default();

    // Up arrow (HID 0x52) at t=100ms, then repeat ticks at 200ms (no), 350ms (yes), 385ms (yes).
    keyboard.report_at(&[0, 0, 0x52, 0, 0, 0, 0, 0], 100, modes, |s| {
        input.extend_from_slice(s);
    });
    assert_eq!(input, b"\x1b[A");
    keyboard.tick(200, modes, |s| input.extend_from_slice(s));
    assert_eq!(input, b"\x1b[A");
    keyboard.tick(350, modes, |s| input.extend_from_slice(s));
    assert_eq!(input, b"\x1b[A\x1b[A");
    keyboard.tick(385, modes, |s| input.extend_from_slice(s));
    assert_eq!(input, b"\x1b[A\x1b[A\x1b[A");

    // Release stops repeat.
    keyboard.report_at(&[0, 0, 0, 0, 0, 0, 0, 0], 400, modes, |s| {
        input.extend_from_slice(s);
    });
    keyboard.tick(500, modes, |s| input.extend_from_slice(s));
    assert_eq!(input, b"\x1b[A\x1b[A\x1b[A");

    // Alt+b (modifier 0x04, HID 0x05) and F1 (HID 0x3a).
    input.clear();
    keyboard.report_at(&[0x04, 0, 0x05, 0, 0, 0, 0, 0], 510, modes, |s| {
        input.extend_from_slice(s);
    });
    keyboard.report_at(&[0, 0, 0x3a, 0, 0, 0, 0, 0], 520, modes, |s| {
        input.extend_from_slice(s);
    });
    assert_eq!(input, b"\x1bb\x1b[[A");
}

#[test]
fn accepts_mouse_and_keyboard_interfaces_on_the_same_device() {
    let mut config = KEYBOARD.to_vec();
    config.extend_from_slice(&[9, 4, 1, 0, 1, 3, 1, 2, 0, 7, 5, 0x82, 3, 4, 0, 10]);
    config[2] = config.len() as u8;
    config[4] = 2;
    let [keyboard, mouse] = interfaces(&config, true, |_| true).unwrap();
    assert_eq!(keyboard.unwrap().endpoint, 1);
    let mouse = mouse.unwrap();
    assert_eq!(mouse.kind, Kind::Mouse);
    assert_eq!(mouse.endpoint, 2);
    assert_eq!(mouse.kind.report_size(), 3);
    assert_eq!(
        interfaces(&config, true, |kind| kind == Kind::Keyboard).unwrap()[1],
        None
    );
    config[38] = 2; // A mouse endpoint must fit all three bytes of the boot report.
    assert_eq!(interfaces(&config, true, |_| true).unwrap()[1], None);
}
