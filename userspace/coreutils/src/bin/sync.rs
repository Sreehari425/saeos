//! Flush all mounted filesystems to persistent storage.

#![no_std]
#![no_main]

use libsaeos::{Args, entry, fs};

entry!(main);

fn main(_args: Args) -> i32 {
    if let Err(err) = fs::sync() {
        return coreutils::report("sync", "/", err);
    }
    0
}
