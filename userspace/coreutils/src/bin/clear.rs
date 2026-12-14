//! `clear`: clear the terminal screen and scrollback using ANSI escape sequences.

#![no_std]
#![no_main]

use libsaeos::{Args, entry, io};

entry!(main);

fn main(_args: Args) -> i32 {
    if io::write_all(1, b"\x1b[H\x1b[2J\x1b[3J").is_err() {
        return 1;
    }
    0
}
