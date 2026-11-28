//! PID 1 applies the local device policy and supervises the console login.
//! It also collects orphans handed to it by the kernel.

#![no_std]
#![no_main]

extern crate alloc;

use libsaeos::accounts::{Account, Accounts};
use libsaeos::errno::check;
use libsaeos::prelude::*;
use libsaeos::process::{self, Fork};
use libsaeos::{Args, entry, env, fs, raw, time};

entry!(main);

const STARTUP_FAILURE: i32 = 127;

fn configure_devices(accounts: &Accounts) -> Result<()> {
    let policy = fs::read_to_string("/etc/saeos/devices")?;
    let mut rules = Vec::new();
    for line in policy.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<_> = line.split_whitespace().collect();
        let [path, group, mode] = fields.as_slice() else {
            return Err(Errno::EINVAL);
        };
        let device = path.strip_prefix("/dev/").ok_or(Errno::EINVAL)?;
        if device.is_empty()
            || device.contains('/')
            || matches!(device, "." | "..")
            || rules.iter().any(|&(existing, _, _)| existing == *path)
        {
            return Err(Errno::EINVAL);
        }
        if fs::metadata(path)?.file_type != fs::FileType::CharDevice {
            return Err(Errno::ENODEV);
        }
        let gid = accounts.group(group).ok_or(Errno::EINVAL)?.gid;
        let mode = u32::from_str_radix(mode, 8).map_err(|_| Errno::EINVAL)?;
        if mode > 0o777 {
            return Err(Errno::EINVAL);
        }
        rules.push((*path, gid, mode));
    }
    for (path, gid, mode) in rules {
        fs::chown(path, None, Some(gid))?;
        fs::chmod(path, mode)?;
    }
    Ok(())
}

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

fn start_shell(account: &Account, groups: &[u32]) -> Option<u64> {
    match process::fork() {
        Ok(Fork::Child) => {
            if let Err(error) = run_shell(account, groups) {
                eprintln!(
                    "init: cannot start console shell for {}: {error}",
                    account.name
                );
            }
            process::exit(STARTUP_FAILURE)
        }
        Ok(Fork::Parent(pid)) => Some(pid),
        Err(error) => {
            eprintln!("init: fork: {error}");
            None
        }
    }
}

fn login() -> Result<(Accounts, String)> {
    let accounts = Accounts::load()?;
    let name = fs::read_to_string("/etc/saeos/console-user")?;
    let name = name.trim();
    let account = accounts.user(name).ok_or(Errno::EINVAL)?;
    if account.uid == 0 {
        return Err(Errno::EPERM);
    }
    if accounts.group_by_id(account.gid).is_none() {
        return Err(Errno::EINVAL);
    }
    configure_devices(&accounts)?;
    Ok((accounts, name.to_string()))
}

fn reap_or_idle() {
    if process::wait(None).is_err() {
        time::sleep(60 * time::NANOS_PER_SECOND);
    }
}

fn main(_args: Args) -> i32 {
    println!("init: SaeOS userspace is up (pid {})", process::id());
    let (accounts, name) = match login() {
        Ok(login) => login,
        Err(error) => {
            eprintln!("init: console configuration failed: {error}");
            loop {
                reap_or_idle();
            }
        }
    };
    let account = accounts.user(&name).expect("validated console account");
    let groups = accounts.supplementary_groups(account);
    let mut shell = start_shell(account, &groups);
    loop {
        if shell.is_none() {
            reap_or_idle();
            continue;
        }
        match process::wait(None) {
            Ok((pid, status)) if Some(pid) == shell => {
                if status.code() == Some(STARTUP_FAILURE) {
                    shell = None;
                } else {
                    println!("init: shell exited; starting a new one");
                    shell = start_shell(account, &groups);
                }
            }
            Ok(_) => {} // An orphan.
            Err(error) => {
                eprintln!("init: waiting for console shell: {error}");
                shell = None;
            }
        }
    }
}
