//! Start an unprivileged session on the console passed down by init.

#![no_std]
#![no_main]

extern crate alloc;

use libsaeos::accounts::{Account, Accounts};
use libsaeos::errno::check;
use libsaeos::prelude::*;
use libsaeos::{Args, entry, env, fs, process, raw};

entry!(main);

const CONSOLE_USER: &str = "/etc/saeos/console-user";

fn run_shell(account: &Account, groups: &[u32]) -> Result<()> {
    check(raw::close_range(3, u32::MAX))?;
    process::set_groups(groups)?;
    process::set_gid(account.gid)?;
    process::set_uid(account.uid)?;
    process::set_current_dir(&account.home)?;

    let environment = [
        format!("HOME={}", account.home),
        format!("USER={}", account.name),
        format!("LOGNAME={}", account.name),
        format!("SHELL={}", account.shell),
        format!("PATH={}", env::var("PATH").unwrap_or("/bin:/sbin")),
        format!("TERM={}", env::var("TERM").unwrap_or("linux")),
    ];
    let environment = environment.each_ref().map(String::as_str);
    let shell_name = account.shell.rsplit('/').next().unwrap_or("sh");

    Err(process::exec(&account.shell, &[shell_name], &environment))
}

fn autologin() -> core::result::Result<(), String> {
    let name = fs::read_to_string(CONSOLE_USER)
        .map_err(|error| format!("cannot read {CONSOLE_USER} ({error})"))?;
    let name = name.trim();
    let accounts =
        Accounts::load().map_err(|error| format!("cannot load accounts and groups ({error})"))?;
    let account = accounts
        .user(name)
        .ok_or_else(|| format!("unknown console account {name:?}"))?;
    if account.uid == 0 {
        return Err(format!(
            "automatic console login is disabled for UID 0 ({name:?})"
        ));
    }
    if accounts.group_by_id(account.gid).is_none() {
        return Err(format!(
            "account {name:?} has unknown primary GID {}",
            account.gid
        ));
    }

    run_shell(account, &accounts.supplementary_groups(account))
        .map_err(|error| format!("cannot start shell for {name:?} ({error})"))
}

fn main(args: Args) -> i32 {
    if args.count() != 2 || args.get(1) != Some(b"--autologin") {
        eprintln!("usage: login --autologin");
        return 2;
    }
    if process::uid() != 0 {
        eprintln!("login: autologin requires UID 0");
        return 1;
    }

    if let Err(error) = autologin() {
        eprintln!("login: {error}");
    }
    1
}
