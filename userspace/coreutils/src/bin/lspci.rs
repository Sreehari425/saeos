//! `lspci [-k] [-v]` lists PCI devices. `-k` shows drivers and `-v` shows BARs.

#![no_std]
#![no_main]

use libsaeos::prelude::*;
use libsaeos::{Args, entry, fs};

entry!(main);

fn main(_args: Args) -> i32 {
    let mut show_drivers = false;
    let mut verbose = false;
    for argument in coreutils::arguments() {
        match argument {
            "-k" => show_drivers = true,
            "-v" => verbose = true,
            "-kv" | "-vk" => {
                show_drivers = true;
                verbose = true;
            }
            _ => {
                eprintln!("usage: lspci [-k] [-v]");
                return 2;
            }
        }
    }

    let path = if show_drivers {
        "/proc/pci-drivers"
    } else {
        "/proc/pci"
    };
    match fs::read_to_string(path) {
        Ok(text) => {
            for line in text.lines() {
                if verbose || !line.starts_with(' ') {
                    println!("{line}");
                }
            }
            0
        }
        Err(error) => coreutils::report("lspci", path, error),
    }
}
