//! Host tests for `/bin/sh`'s interactive line editor (`userspace/sh/src/line_edit.rs`).

use crate::sh_line_edit::{EditEvent, History, LineEditor};

fn drive(bytes: &[u8], history: &History) -> (EditEvent, Vec<u8>) {
    let mut ed = LineEditor::new(String::from("$ "));
    let mut out = Vec::new();
    for &b in bytes {
        let ev = ed.feed(b, history, &mut out);
        if ev != EditEvent::Continue {
            return (ev, out);
        }
    }
    (EditEvent::Continue, out)
}

#[test]
fn cursor_arrows_midline_edit_home_end_and_delete() {
    let h = History::new();
    // Type "helo", Left twice, insert 'l', End, '!', Enter -> "hello!"
    let (ev, _) = drive(b"helo\x1b[D\x1b[Dl\x1b[4~!\r", &h);
    assert_eq!(ev, EditEvent::Submit(String::from("hello!")));

    // Type "abcde", Home, Delete ('a'), Right, Ctrl-K -> "b"
    let (ev, _) = drive(b"abcde\x1b[1~\x1b[3~\x1b[C\x0b\r", &h);
    assert_eq!(ev, EditEvent::Submit(String::from("b")));

    // Ctrl-Left word jump & insert.
    let (ev, _) = drive(b"echo world\x1b[1;5Dhello \r", &h);
    assert_eq!(ev, EditEvent::Submit(String::from("echo hello world")));

    // Ctrl-W kills previous word, Ctrl-U kills to start.
    let (ev, _) = drive(b"one two three\x17four\r", &h);
    assert_eq!(ev, EditEvent::Submit(String::from("one two four")));
    let (ev, _) = drive(b"discard\x15kept\r", &h);
    assert_eq!(ev, EditEvent::Submit(String::from("kept")));
}

#[test]
fn history_navigation_and_draft_preservation() {
    let mut h = History::new();
    h.push("first");
    h.push("second");

    // Type draft "dr", Up -> "second", Up -> "first", Down -> "second", Down -> "dr", Enter.
    let (ev, _) = drive(b"dr\x1b[A\x1b[A\x1b[B\x1b[B\r", &h);
    assert_eq!(ev, EditEvent::Submit(String::from("dr")));

    // Up once and submit -> "second".
    let (ev, _) = drive(b"\x1b[A\r", &h);
    assert_eq!(ev, EditEvent::Submit(String::from("second")));
}

#[test]
fn ctrl_c_ctrl_d_ctrl_l_and_utf8() {
    let h = History::new();
    let (ev, out) = drive(b"partial\x03", &h);
    assert_eq!(ev, EditEvent::Interrupted);
    assert!(out.ends_with(b"^C\n"));

    let (ev, _) = drive(b"\x04", &h);
    assert_eq!(ev, EditEvent::Eof);

    let (ev, out) = drive(b"hi\x0c\r", &h);
    assert_eq!(ev, EditEvent::Submit(String::from("hi")));
    assert!(out.windows(7).any(|w| w == b"\x1b[2J\x1b[H"));

    // UTF-8 backspace erases whole character cleanly.
    let (ev, _) = drive("café\x7fe\r".as_bytes(), &h);
    assert_eq!(ev, EditEvent::Submit(String::from("cafe")));
}
