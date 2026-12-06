#[path = "../../../kernel/src/drivers/mouse_packet.rs"]
mod mouse_packet;
#[path = "../../../kernel/src/drivers/text_mouse.rs"]
mod text_mouse;
use crate::tty;

use mouse_packet::{LEFT, MIDDLE, Microsoft, Motion, Ps2};
use text_mouse::{Screen, TextMouse};

#[test]
fn devices_normalize_motion_and_buttons() {
    let motion = Motion {
        dx: -31,
        dy: 42,
        buttons: LEFT | MIDDLE,
    };
    let mut ps2 = Ps2::default();
    assert_eq!(ps2.feed(0), None);
    assert_eq!(ps2.feed(0x3d), None);
    assert_eq!(ps2.feed(225), None);
    assert_eq!(ps2.feed(214), Some(motion));
    let mut serial = Microsoft::default();
    assert_eq!(serial.feed(0x40), None);
    assert_eq!(serial.feed(0x73), None); // A new header resynchronizes.
    assert_eq!(serial.feed(33), None);
    assert_eq!(serial.feed(42), Some(motion));
    assert_eq!(mouse_packet::usb(&[5, 225, 42, 100]), Some(motion));
    assert_eq!(mouse_packet::usb(&[5, 225]), None);
}

struct TestScreen {
    flipped: [bool; 8],
}

impl Screen for TestScreen {
    fn size(&self) -> (usize, usize) {
        (4, 2)
    }

    fn byte(&self, cell: usize) -> u8 {
        b"abc defg"[cell]
    }

    fn invert(&mut self, cell: usize) {
        self.flipped[cell] ^= true;
    }
}

#[test]
fn reverse_drag_copies_rows_and_middle_click_requests_one_paste() {
    let mut screen = TestScreen {
        flipped: [false; 8],
    };
    let mut mouse = TextMouse::new();
    let mut clipboard = Vec::new();
    let mut report = |dx, dy, buttons, previous| {
        mouse.motion(
            &mut screen,
            Motion { dx, dy, buttons },
            0,
            previous,
            &mut clipboard,
        )
    };
    assert!(!report(0, 0, LEFT, 0));
    assert!(!report(-8, -16, LEFT, LEFT));
    assert!(!report(0, 0, 0, LEFT));
    assert!(report(0, 0, MIDDLE, 0));
    assert!(!report(0, 0, MIDDLE, MIDDLE));
    assert_eq!(clipboard, b"bc\ndef");
    assert_eq!(
        screen.flipped,
        [false, true, true, true, true, true, true, false]
    );
    mouse.overlay(&mut screen);
    assert_eq!(screen.flipped, [false; 8]);
    mouse.clear_selection();
    mouse.overlay(&mut screen);
    mouse.motion(
        &mut screen,
        Motion {
            dx: 0,
            dy: 0,
            buttons: LEFT,
        },
        1,
        0,
        &mut clipboard,
    );
    mouse.disconnect(&mut screen, 1);
    assert_eq!(
        screen.flipped,
        [false, true, false, false, false, false, false, false]
    );
    assert_eq!(clipboard, b"bc\ndef");
}
