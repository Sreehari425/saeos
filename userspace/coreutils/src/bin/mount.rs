//! Mount filesystems:
//! - `mount`                               — list active mounts (`/proc/mounts`)
//! - `mount -a`                            — mount all auto entries from `/etc/fstab`
//! - `mount <target>`                      — mount matching entry from `/etc/fstab`
//! - `mount [-t fstype] [-r] <src> <dst>`  — mount explicitly

#![no_std]
#![no_main]

extern crate alloc;

use libsaeos::errno::Errno;
use libsaeos::{Args, entry, fs, fstab};

entry!(main);

fn ensure_dir_all(path: &str) {
    for (end, _) in path.match_indices('/') {
        if end != 0 {
            let _ = fs::create_dir(&path[..end]);
        }
    }
    let _ = fs::create_dir(path);
}

fn mount_all() -> i32 {
    let contents = match fs::read_to_string("/etc/fstab") {
        Ok(c) => c,
        Err(err) => return coreutils::report("mount", "/etc/fstab", err),
    };
    let mut status = 0;
    for entry in fstab::parse(&contents) {
        if entry.noauto {
            continue;
        }
        ensure_dir_all(&entry.target);
        match fs::mount(&entry.source, &entry.target, &entry.fstype, entry.read_only) {
            Ok(()) | Err(Errno::EBUSY) => {}
            Err(_) if entry.nofail => {}
            Err(err) => {
                status = coreutils::report("mount", &entry.target, err);
            }
        }
    }
    status
}

fn main(_args: Args) -> i32 {
    let arguments = coreutils::arguments();
    if arguments.is_empty() {
        match fs::read("/proc/mounts") {
            Ok(bytes) => {
                libsaeos::write(1, &bytes);
                return 0;
            }
            Err(err) => return coreutils::report("mount", "/proc/mounts", err),
        }
    }

    let mut fstype = "ext2";
    let mut read_only = false;
    let mut all = false;
    let mut i = 0;
    let mut positional = alloc::vec::Vec::new();
    while i < arguments.len() {
        match arguments[i] {
            "-a" => {
                all = true;
                i += 1;
            }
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

    if all {
        return mount_all();
    }

    if positional.len() == 1 {
        let wanted = positional[0];
        let contents = match fs::read_to_string("/etc/fstab") {
            Ok(c) => c,
            Err(err) => return coreutils::report("mount", "/etc/fstab", err),
        };
        let Some(entry) = fstab::parse(&contents)
            .into_iter()
            .find(|e| e.target == wanted || e.source == wanted)
        else {
            return coreutils::report("mount", wanted, Errno::ENOENT);
        };
        ensure_dir_all(&entry.target);
        if let Err(err) = fs::mount(
            &entry.source,
            &entry.target,
            &entry.fstype,
            read_only || entry.read_only,
        ) {
            return coreutils::report("mount", &entry.target, err);
        }
        return 0;
    }

    if positional.len() != 2 {
        libsaeos::write(
            2,
            b"usage: mount [-a | <target> | [-t ext2|ramfs] [-r] <source> <target>]\n",
        );
        return 1;
    }
    if let Err(err) = fs::mount(positional[0], positional[1], fstype, read_only) {
        return coreutils::report("mount", positional[1], err);
    }
    0
}
