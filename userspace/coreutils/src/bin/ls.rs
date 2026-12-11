//! `ls [-adil] [--] [PATH...]`: list directories (sorted), or name files.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::borrow::Cow;
use libsaeos::accounts::Accounts;
use libsaeos::fs::{self, FileType, Metadata};
use libsaeos::prelude::*;
use libsaeos::time::NANOS_PER_SECOND;
use libsaeos::{Args, entry};

entry!(main);

fn mode_string(metadata: Metadata) -> [u8; 10] {
    let mut mode = *b"----------";
    mode[0] = match metadata.file_type {
        FileType::Directory => b'd',
        FileType::File => b'-',
        FileType::CharDevice => b'c',
        FileType::Other => b'?',
    };
    for (index, &permission) in b"rwxrwxrwx".iter().enumerate() {
        if metadata.mode & (0o400 >> index) != 0 {
            mode[index + 1] = permission;
        }
    }
    mode
}

fn format_mtime(nanoseconds: u64) -> String {
    const SECONDS_PER_DAY: u64 = 86_400;
    let seconds = nanoseconds / NANOS_PER_SECOND;
    let hour = seconds % SECONDS_PER_DAY / 3600;
    let minute = seconds / 60 % 60;
    let mut day = seconds / SECONDS_PER_DAY;
    let mut year = 1970u32;
    let mut leap;
    loop {
        leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days_in_year = 365 + u64::from(leap);
        if day < days_in_year {
            break;
        }
        day -= days_in_year;
        year += 1;
    }

    let months = [
        ("Jan", 31),
        ("Feb", 28 + u64::from(leap)),
        ("Mar", 31),
        ("Apr", 30),
        ("May", 31),
        ("Jun", 30),
        ("Jul", 31),
        ("Aug", 31),
        ("Sep", 30),
        ("Oct", 31),
        ("Nov", 30),
        ("Dec", 31),
    ];
    for (month, days_in_month) in months {
        if day < days_in_month {
            return format!("{:02} {month} {hour:02}:{minute:02}", day + 1);
        }
        day -= days_in_month;
    }
    unreachable!("day of year must fall within a month")
}

fn print_long(name: &str, metadata: Metadata, accounts: Option<&Accounts>) {
    let mode = mode_string(metadata);
    let mode = core::str::from_utf8(&mode).unwrap();
    let owner = accounts
        .and_then(|db| db.user_by_id(metadata.uid))
        .map(|user| Cow::Borrowed(user.name.as_str()))
        .unwrap_or_else(|| Cow::Owned(metadata.uid.to_string()));
    let size = if metadata.file_type == FileType::Directory {
        Cow::Borrowed("-")
    } else {
        Cow::Owned(metadata.size.to_string())
    };
    let modified = metadata
        .mtime_ns
        .map(|time| Cow::Owned(format_mtime(time)))
        .unwrap_or(Cow::Borrowed("-"));
    println!(
        "{mode} {:>3} {size:>8} {owner:<8} {modified:>12}  {name}",
        metadata.nlink
    );
}

fn print_entry(
    name: &str,
    metadata: Metadata,
    accounts: Option<&Accounts>,
    long: bool,
    inode: bool,
) {
    if inode {
        print!("{} ", metadata.inode);
    }
    if long {
        print_long(name, metadata, accounts);
    } else {
        println!("{name}");
    }
}

fn main(_args: Args) -> i32 {
    let mut paths = Vec::new();
    let mut long = false;
    let mut all = false;
    let mut directory = false;
    let mut inode = false;
    let mut parse_options = true;
    for arg in coreutils::arguments() {
        if !parse_options || arg == "-" || !arg.starts_with('-') {
            paths.push(arg);
            continue;
        }
        if arg == "--" {
            parse_options = false;
            continue;
        }
        for option in arg[1..].chars() {
            match option {
                'a' => all = true,
                'd' => directory = true,
                'i' => inode = true,
                'l' => long = true,
                _ => {
                    eprintln!("ls: invalid option -- '{option}'");
                    eprintln!("usage: ls [-adil] [--] [PATH...]");
                    return 2;
                }
            }
        }
    }
    if paths.is_empty() {
        paths.push(".");
    }
    let accounts = if long { Accounts::load().ok() } else { None };
    let mut status = 0;
    let headings = paths.len() > 1;
    for path in paths {
        match fs::metadata(path) {
            Ok(metadata) if metadata.file_type == FileType::Directory && !directory => {
                let entries = match fs::read_dir(path) {
                    Ok(entries) => entries,
                    Err(error) => {
                        status = coreutils::report("ls", path, error);
                        continue;
                    }
                };
                let mut names: Vec<&str> = entries
                    .iter()
                    .map(|entry| entry.name.as_str())
                    .filter(|name| all || !name.starts_with('.'))
                    .collect();
                if all {
                    names.extend([".", ".."]);
                }
                names.sort_unstable();
                if headings {
                    println!("{path}:");
                }
                for name in names {
                    if !long && !inode {
                        println!("{name}");
                        continue;
                    }
                    let entry_path = format!("{}/{name}", path.trim_end_matches('/'));
                    match fs::metadata(&entry_path) {
                        Ok(metadata) => print_entry(name, metadata, accounts.as_ref(), long, inode),
                        Err(error) => {
                            println!(
                                "?????????? {:>3} {:>8} {:<8} {:>12}  {name}",
                                "?", "?", "?", "?"
                            );
                            status = coreutils::report("ls", &entry_path, error);
                        }
                    }
                }
            }
            Ok(metadata) => print_entry(path, metadata, accounts.as_ref(), long, inode),
            Err(error) => status = coreutils::report("ls", path, error),
        }
    }
    status
}
