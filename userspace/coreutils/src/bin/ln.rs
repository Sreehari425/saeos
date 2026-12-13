//! Create hard or symbolic links: `ln [-s] <target> <linkpath>`.

#![no_std]
#![no_main]

use libsaeos::{Args, entry, fs};

entry!(main);

fn main(_args: Args) -> i32 {
    let arguments = coreutils::arguments();
    let (symbolic, rest) = match arguments.as_slice() {
        ["-s", rest @ ..] => (true, rest),
        rest => (false, rest),
    };
    if rest.len() != 2 {
        libsaeos::write(2, b"usage: ln [-s] <target> <linkpath>\n");
        return 1;
    }
    let res = if symbolic {
        fs::symlink(&rest[0], &rest[1])
    } else {
        fs::link(&rest[0], &rest[1])
    };
    if let Err(err) = res {
        return coreutils::report("ln", &rest[1], err);
    }
    0
}
