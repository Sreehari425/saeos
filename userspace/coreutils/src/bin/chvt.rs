//! `chvt N`: switch to virtual terminal N (1..=6).

#![no_std]
#![no_main]

use libsaeos::io::File;
use libsaeos::{Args, entry, eprintln, tty};

entry!(main);

fn main(args: Args) -> i32 {
    let Some(arg) = args
        .get(1)
        .and_then(|bytes| core::str::from_utf8(bytes).ok())
    else {
        eprintln!("usage: chvt N");
        return 2;
    };
    let Ok(vt) = arg.parse::<u16>() else {
        eprintln!("chvt: invalid virtual terminal: {arg}");
        return 2;
    };
    let file =
        File::open_read_write("/dev/tty1").or_else(|_| File::open_read_write("/dev/console"));
    let Ok(file) = file else {
        eprintln!("chvt: cannot open console");
        return 1;
    };
    if let Err(err) = tty::vt_activate(file.fd(), vt) {
        eprintln!("chvt: VT_ACTIVATE {vt}: {err}");
        return 1;
    }
    if let Err(err) = tty::vt_wait_active(file.fd(), vt) {
        eprintln!("chvt: VT_WAITACTIVE {vt}: {err}");
        return 1;
    }
    0
}
