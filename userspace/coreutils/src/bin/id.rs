//! Print the calling process's identity and group memberships.

#![no_std]
#![no_main]

use libsaeos::accounts::Accounts;
use libsaeos::prelude::*;
use libsaeos::{Args, entry, process};

entry!(main);

fn print_id(id: u32, name: Option<&str>) {
    print!("{id}");
    if let Some(name) = name {
        print!("({name})");
    }
}

fn main(_args: Args) -> i32 {
    let groups = match process::groups() {
        Ok(groups) => groups,
        Err(error) => return coreutils::report("id", "groups", error),
    };
    let accounts = Accounts::load().ok();
    let uid = process::uid();
    let gid = process::gid();
    let group_name = |gid| {
        accounts
            .as_ref()?
            .group_by_id(gid)
            .map(|group| group.name.as_str())
    };

    print!("uid=");
    print_id(
        uid,
        accounts
            .as_ref()
            .and_then(|db| db.user_by_id(uid))
            .map(|user| user.name.as_str()),
    );
    print!(" gid=");
    print_id(gid, group_name(gid));
    print!(" groups=");
    print_id(gid, group_name(gid));
    for group in groups.into_iter().filter(|&group| group != gid) {
        print!(",");
        print_id(group, group_name(group));
    }
    println!();
    0
}
