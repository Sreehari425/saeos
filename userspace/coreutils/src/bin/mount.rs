//! Mount a filesystem: `mount [-t fstype] [-r] <source> <target>`.

#![no_std]
#![no_main]

use libsaeos::{Args, entry, fs};

entry!(main);

fn main(_args: Args) -> i32 {
    let arguments = coreutils::arguments();
    let mut fstype = "ext2";
    let mut read_only = false;
    let mut i = 0;
    let mut positional = alloc::vec::Vec::new();
    while i < arguments.len() {
        match arguments[i] {
            "-t" if i + 1 < arguments.len() => {
                fstype = arguments[i + 1];
                i += 2;
            }
            "-r" | "--read-only" => {
                read_only = true;
                i += 1;
            }
            other => {
                positional.push(other);
                i += 1;
            }
        }
    }
    if positional.len() != 2 {
        libsaeos::write(2, b"usage: mount [-t ext2|ramfs] [-r] <source> <target>\n");
        return 1;
    }
    if let Err(err) = fs::mount(positional[0], positional[1], fstype, read_only) {
        return coreutils::report("mount", positional[1], err);
    }
    0
}

extern crate alloc;
