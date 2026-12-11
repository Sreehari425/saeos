//! Remove files or directories.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use libsaeos::errno::{Errno, Result};
use libsaeos::{Args, entry, fs};

entry!(main);

fn remove(path: &str, recursive: bool, force: bool) -> Result<()> {
    match fs::remove_file(path) {
        Err(Errno::ENOENT) if force => Ok(()),
        Err(Errno::EISDIR) if recursive => {
            match fs::remove_dir(path) {
                Err(Errno::ENOTEMPTY) => {}
                result => return result,
            }
            for entry in fs::read_dir(path)? {
                remove(&format!("{path}/{}", entry.name), true, force)?;
            }
            fs::remove_dir(path)
        }
        Err(Errno::EISDIR) => fs::remove_dir(path),
        result => result,
    }
}

fn main(_args: Args) -> i32 {
    let arguments = coreutils::arguments();
    let mut operands = arguments.as_slice();
    let (mut recursive, mut force) = (false, false);
    while let Some((option, rest)) = operands.split_first() {
        if *option == "--" {
            operands = rest;
            break;
        }
        let Some(flags) = option.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            break;
        };
        for flag in flags.bytes() {
            match flag {
                b'f' => force = true,
                b'r' | b'R' => recursive = true,
                _ => return coreutils::report("rm", option, Errno::EINVAL),
            }
        }
        operands = rest;
    }
    let mut status = 0;
    for path in operands {
        let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        let result = if !path.is_empty() && matches!(name, "" | "." | "..") {
            Err(Errno::EINVAL)
        } else {
            remove(path, recursive, force)
        };
        if let Err(error) = result {
            status = coreutils::report("rm", path, error);
        }
    }
    status
}
