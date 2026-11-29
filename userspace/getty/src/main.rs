//! Prepare a terminal supplied by PID 1 and hand it to login.

#![no_std]
#![no_main]

extern crate alloc;

use libsaeos::prelude::*;
use libsaeos::{Args, entry, env, process, session};

entry!(main);

fn start(terminal: u32, term: &str, mode: &str) -> Result<()> {
    if process::uid() != 0 {
        return Err(Errno::EPERM);
    }
    process::ignore_sigint(true)?;
    session::prepare_terminal(terminal)?;
    let term = format!("TERM={term}");
    let path = format!("PATH={}", env::var("PATH").unwrap_or("/bin:/sbin"));
    Err(process::exec(
        "/bin/login",
        &["login", mode, "--prepared-terminal"],
        &[&path, &term],
    ))
}

fn main(args: Args) -> i32 {
    let argument = |index| {
        args.get(index)
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
    };
    let fd = argument(1).and_then(|value| value.parse().ok());
    let term = argument(2).filter(|value| !value.is_empty());
    let mode = argument(3).filter(|value| matches!(*value, "--autologin" | "--password"));
    let (4, Some(fd), Some(term), Some(mode)) = (args.count(), fd, term, mode) else {
        eprintln!("usage: getty FD TERM --autologin | --password");
        return 2;
    };
    if let Err(error) = start(fd, term, mode) {
        eprintln!("getty: cannot start login ({error})");
        return 1;
    }
    0
}
