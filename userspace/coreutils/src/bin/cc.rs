//! Clang driver defaults for the installed SaeOS static C SDK.

#![no_std]
#![no_main]

use libsaeos::prelude::*;
use libsaeos::{Args, entry, process};

entry!(main);

fn main(_args: Args) -> i32 {
    let original = coreutils::arguments();
    let mut args = alloc::vec![
        "/bin/clang",
        "--target=x86_64-unknown-linux-gnu",
        "-nostdinc",
        "-isystem",
        "/usr/include",
        "-isystem",
        "/usr/lib/clang/23/include",
        "-U__linux__",
        "-U__linux",
        "-Ulinux",
        "-D__saeos__",
        "-fno-pie",
        "-fno-stack-protector",
        "-ftls-model=local-exec",
    ];
    let mut link = !original.is_empty();
    for &arg in &original {
        if matches!(
            arg,
            "-c" | "-S" | "-E" | "-M" | "-MM" | "-fsyntax-only" | "--version" | "--help" | "-###"
        ) || arg.starts_with("-dump")
            || arg.starts_with("-print-")
        {
            link = false;
        }
    }
    if link {
        args.extend([
            "-nostdlib",
            "-static",
            "--ld-path=/bin/ld.lld",
            "-L/usr/lib",
            "-Wl,-T,/usr/lib/saeos/user.ld,--no-pie,--gc-sections",
            "/usr/lib/crt1.o",
        ]);
    }
    args.extend(original);
    if link {
        args.extend([
            "-x",
            "none",
            "-Wl,--start-group",
            "/usr/lib/libc.a",
            "/usr/lib/saeos/libclang_rt.builtins.a",
            "-Wl,--end-group",
        ]);
    }
    let error = process::exec_inherit("/bin/clang", &args);
    eprintln!("cc: /bin/clang: {error}");
    127
}

extern crate alloc;
