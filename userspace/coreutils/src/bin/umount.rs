//! Unmount a filesystem: `umount <target>`.

#![no_std]
#![no_main]

use libsaeos::{Args, entry, fs};

entry!(main);

fn main(_args: Args) -> i32 {
    let arguments = coreutils::arguments();
    if arguments.len() != 1 {
        libsaeos::write(2, b"usage: umount <target>\n");
        return 1;
    }
    if let Err(err) = fs::umount(&arguments[0]) {
        return coreutils::report("umount", &arguments[0], err);
    }
    0
}
