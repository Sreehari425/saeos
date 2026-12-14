//! Host tests for the pure VT100 / ANSI / `TERM=linux` terminal emulator.

use crate::vt::{CellAttrs, ColorSpec, DEFAULT_PALETTE, VtScreen};

fn row_text(vt: &VtScreen, row: usize) -> String {
    let mut s = String::new();
    for c in 0..vt.cols() {
        s.push(vt.visible_cell(c, row).ch);
    }
    s.trim_end().to_string()
}

#[test]
fn basic_text_crlf_and_pending_wrap() {
    let mut vt = VtScreen::new(5, 3);
    vt.write_bytes(b"hello");
    // Pending wrap (xenl): cursor stays at col 4, row 0 until the next char!
    assert_eq!(vt.cursor(), (4, 0));
    assert_eq!(row_text(&vt, 0), "hello");
    assert_eq!(row_text(&vt, 1), "");
    vt.write_bytes(b"!");
    assert_eq!(vt.cursor(), (1, 1));
    assert_eq!(row_text(&vt, 1), "!");
    // LF alone keeps column; CR resets column.
    vt.write_bytes(b"\nX\rY");
    assert_eq!(vt.cursor(), (1, 2));
    assert_eq!(row_text(&vt, 2), "YX");
}

#[test]
fn cursor_motion_erase_and_editing() {
    let mut vt = VtScreen::new(10, 4);
    vt.write_bytes(b"abcdef\x1b[3D\x1b[2P"); // delete 'd','e' -> "abcf"
    assert_eq!(row_text(&vt, 0), "abcf");
    vt.write_bytes(b"\x1b[1;2H\x1b[2@XY"); // insert 2 chars at col 1 -> "aXYbcf"
    assert_eq!(row_text(&vt, 0), "aXYbcf");
    vt.write_bytes(b"\x1b[K"); // erase to end of line from col 3 -> "aXY"
    assert_eq!(row_text(&vt, 0), "aXY");
    vt.write_bytes(b"\x1b[2;1Hrow2\x1b[3;1Hrow3\x1b[2J\x1b[Hok");
    assert_eq!(row_text(&vt, 0), "ok");
    assert_eq!(row_text(&vt, 1), "");
    assert_eq!(row_text(&vt, 2), "");
}

#[test]
fn scroll_region_and_insert_delete_lines() {
    let mut vt = VtScreen::new(10, 5);
    vt.write_bytes(b"r0\r\nr1\r\nr2\r\nr3\r\nr4");
    // Restrict scroll region to rows 2..4 (1-based => indices 1..=3).
    vt.write_bytes(b"\x1b[2;4r\x1b[4;1H\nNEW");
    assert_eq!(row_text(&vt, 0), "r0");
    assert_eq!(row_text(&vt, 1), "r2");
    assert_eq!(row_text(&vt, 2), "r3");
    assert_eq!(row_text(&vt, 3), "NEW");
    assert_eq!(row_text(&vt, 4), "r4");
    // Reverse index at top of scroll region scrolls region down.
    vt.write_bytes(b"\x1b[2;1H\x1bMTOP");
    assert_eq!(row_text(&vt, 1), "TOP");
    assert_eq!(row_text(&vt, 2), "r2");
    assert_eq!(row_text(&vt, 3), "r3");
    assert_eq!(row_text(&vt, 4), "r4");
}

#[test]
fn sgr_colors_attributes_and_truecolor() {
    let mut vt = VtScreen::new(10, 2);
    vt.write_bytes(b"\x1b[1;4;31;44mA\x1b[38;2;10;20;30;48;5;200mB\x1b[0mC");
    let a = vt.visible_cell(0, 0);
    assert_eq!(a.ch, 'A');
    assert_eq!(a.fg, ColorSpec::Indexed(1));
    assert_eq!(a.bg, ColorSpec::Indexed(4));
    assert!(a.attrs.contains(CellAttrs::BOLD));
    assert!(a.attrs.contains(CellAttrs::UNDERLINE));

    let b = vt.visible_cell(1, 0);
    assert_eq!(b.ch, 'B');
    assert_eq!(b.fg, ColorSpec::Rgb(10, 20, 30));
    assert_eq!(b.bg, ColorSpec::Indexed(200));

    let c = vt.visible_cell(2, 0);
    assert_eq!(c.ch, 'C');
    assert_eq!(c.fg, ColorSpec::DefaultFg);
    assert_eq!(c.bg, ColorSpec::DefaultBg);
    assert_eq!(c.attrs, CellAttrs::EMPTY);
}

#[test]
fn alternate_screen_and_saved_cursor() {
    let mut vt = VtScreen::new(10, 3);
    vt.write_bytes(b"main\r\nline2");
    assert_eq!(vt.cursor(), (5, 1));
    vt.write_bytes(b"\x1b[?1049hALT");
    assert!(vt.is_alt_screen());
    assert_eq!(row_text(&vt, 0), "ALT");
    assert_eq!(row_text(&vt, 1), "");
    vt.write_bytes(b"\x1b[?1049l");
    assert!(!vt.is_alt_screen());
    assert_eq!(row_text(&vt, 0), "main");
    assert_eq!(row_text(&vt, 1), "line2");
    assert_eq!(vt.cursor(), (5, 1));
}

#[test]
fn utf8_dec_graphics_osc_and_queries() {
    let mut vt = VtScreen::new(20, 4);
    vt.write_bytes("─│┌┐".as_bytes());
    assert_eq!(vt.visible_cell(0, 0).ch, '─');
    assert_eq!(vt.visible_cell(1, 0).ch, '│');
    assert_eq!(vt.visible_cell(2, 0).ch, '┌');
    assert_eq!(vt.visible_cell(3, 0).ch, '┐');

    // DEC Special Graphics via G0 (\x1b(0) and back (\x1b(B).
    vt.write_bytes(b"\x1b(0qxlk\x1b(BA");
    assert_eq!(vt.visible_cell(4, 0).ch, '─');
    assert_eq!(vt.visible_cell(5, 0).ch, '│');
    assert_eq!(vt.visible_cell(6, 0).ch, '┌');
    assert_eq!(vt.visible_cell(7, 0).ch, '┐');
    assert_eq!(vt.visible_cell(8, 0).ch, 'A');

    // OSC window title is silently ignored; Linux palette ]P updates palette.
    vt.write_bytes(b"\x1b]0;my title\x07\x1b]P1ff1122\x07");
    assert_eq!(vt.palette()[1], (0xff, 0x11, 0x22));
    vt.write_bytes(b"\x1b]R\x07");
    assert_eq!(vt.palette()[1], DEFAULT_PALETTE[1]);

    // DSR (6n) and DA (c) replies.
    vt.write_bytes(b"\x1b[3;5H\x1b[6n\x1b[c");
    assert_eq!(vt.take_responses(), b"\x1b[3;5R\x1b[?6c");
}

#[test]
fn scrollback_and_viewport_snapping() {
    let mut vt = VtScreen::new(8, 3);
    for i in 0..6 {
        vt.write_bytes(format!("L{i}\r\n").as_bytes());
    }
    assert!(vt.scrollback_len() >= 3);
    assert!(vt.scroll_view(2));
    assert_eq!(vt.scroll_offset(), 2);
    assert!(!vt.cursor_visible());
    // Writing new output snaps back to bottom.
    vt.write_bytes(b"Z");
    assert_eq!(vt.scroll_offset(), 0);
    assert!(vt.cursor_visible());
}
