//! Read/write registered runtime settings and apply saved assignments.
#![no_std]
#![no_main]
use libsaeos::prelude::*;
use libsaeos::{Args, entry, sysctl};
entry!(main);
fn main(_: Args) -> i32 {
    let args = coreutils::arguments();
    let failure = |key: &str, error| {
        libsaeos::eprintln!("sysctl: {key}: {error}");
        1
    };
    match args.as_slice() {
        [key] if *key == "-a" => match sysctl::keys() {
            Ok(keys) => {
                let mut status = 0;
                for key in keys {
                    match sysctl::read(&key) {
                        Ok(value) => println!("{key} = {}", value.trim_end()),
                        Err(error) => status = failure(&key, error),
                    }
                }
                status
            }
            Err(error) => failure("-a", error),
        },
        [flag] | [flag, _] if *flag == "-p" => {
            let path = args.get(1).copied().unwrap_or("/etc/sysctl.conf");
            match sysctl::load(path, |line, key, error| {
                eprintln!("sysctl: {path}:{line}: {key}: {error}")
            }) {
                Ok(()) => 0,
                Err(error) => failure(path, error),
            }
        }
        [flag, text] if *flag == "-w" => match sysctl::assignment(text) {
            Ok(Some((key, value))) => match sysctl::write(key, value) {
                Ok(()) => {
                    println!("{key} = {value}");
                    0
                }
                Err(error) => failure(key, error),
            },
            _ => {
                eprintln!("sysctl: invalid assignment");
                2
            }
        },
        [key] if !key.starts_with('-') => match sysctl::read(key) {
            Ok(value) => {
                println!("{key} = {}", value.trim_end());
                0
            }
            Err(error) => failure(key, error),
        },
        _ => {
            eprintln!("usage: sysctl key | -w key=value | -p [file] | -a");
            2
        }
    }
}
