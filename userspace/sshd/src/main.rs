//! SaeOS SSH server. Only the broker runs as root.
#![no_std]
#![no_main]

extern crate alloc;

macro_rules! diagnostic {
    ($($argument:tt)*) => {{
        if let Ok(mut console) = libsaeos::io::File::open_read_write("/dev/console") {
            let _ = console.write_all(alloc::format!("{}\n", format_args!($($argument)*)).as_bytes());
        }
    }};
}

mod broker;
mod channel;
mod crypto;
mod exchange;
mod ipc;
mod policy;
mod privilege;
mod stream;
mod terminal;
mod transport;
mod wire;
mod worker;

use libsaeos::{Args, Errno, Result, entry};

entry!(main);

fn argument(args: &Args, index: usize) -> Result<u32> {
    let bytes = args.get(index).ok_or(Errno::EINVAL)?;
    core::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or(Errno::EINVAL)
}

fn main(args: Args) -> i32 {
    let result = if args.count() == 1 {
        broker::serve()
    } else if args.count() == 9 && args.get(1) == Some(b"--worker") {
        let worker = || {
            worker::run(
                argument(&args, 2)?,
                argument(&args, 3)?,
                argument(&args, 4)?,
                argument(&args, 5)?,
                argument(&args, 6)?,
                argument(&args, 7)?,
                args.get(8).ok_or(Errno::EINVAL)?,
            )
        };
        return worker().map_or(1, |()| 0);
    } else {
        Err(Errno::EINVAL)
    };
    result.map_or_else(
        |error| {
            diagnostic!("sshd: server stopped ({error})");
            1
        },
        |()| 0,
    )
}
