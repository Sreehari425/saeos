//! PID 1 applies the local device policy and supervises the console login.
//! It also collects orphans handed to it by the kernel.

#![no_std]
#![no_main]

extern crate alloc;

use libsaeos::accounts::Accounts;
use libsaeos::io::File;
use libsaeos::prelude::*;
use libsaeos::process::{self, Fork};
use libsaeos::{Args, entry, fs, session, time, tty};

entry!(main);

const LOGIN: &str = "/bin/login";

fn configure_devices() -> Result<()> {
    let groups = fs::read_to_string("/etc/group")?;
    let accounts = Accounts::parse("", &groups)?;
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

fn login_option(first_login: bool) -> Result<&'static str> {
    match fs::read_to_string("/etc/saeos/console-mode") {
        Ok(mode) => match mode.trim() {
            "autologin" => Ok("--autologin"),
            "autologin-once" if first_login => Ok("--autologin"),
            "autologin-once" | "password" => Ok("--password"),
            _ => Err(Errno::EINVAL),
        },
        Err(Errno::ENOENT) => Ok("--autologin"),
        Err(error) => Err(error),
    }
}

fn start_login(first_login: bool) -> Result<u64> {
    let console = File::open_read_write("/dev/console")?;
    tty::renew_console(console.fd())?;
    session::install_stdio(console.fd())?;
    drop(console);

    let option = login_option(first_login)?;
    match process::fork()? {
        Fork::Child => {
            let error = process::exec_inherit(LOGIN, &["login", option]);
            eprintln!("init: cannot start {LOGIN} ({error})");
            process::exit(1);
        }
        Fork::Parent(pid) => Ok(pid),
    }
}

fn wait_for_login(login: u64) {
    loop {
        match process::wait(None) {
            Ok((pid, _)) if pid == login => return,
            Ok(_) => {} // An adopted child.
            Err(error) => {
                eprintln!("init: waiting for console login ({error})");
                return;
            }
        }
    }
}

fn main(_args: Args) -> i32 {
    println!("init: SaeOS userspace is up (pid {})", process::id());
    let mut next_launch = time::now();
    let mut devices_configured = false;
    let mut first_login = true;
    loop {
        time::sleep_until(next_launch);
        // Collect any adopted children that exited during the restart delay.
        while matches!(process::try_wait(None), Ok(Some(_))) {}
        if !devices_configured {
            if let Err(error) = configure_devices() {
                eprintln!("init: device configuration failed ({error})");
                next_launch = time::now().saturating_add(time::NANOS_PER_SECOND);
                continue;
            }
            devices_configured = true;
        }
        next_launch = time::now().saturating_add(time::NANOS_PER_SECOND);
        match start_login(first_login) {
            Ok(pid) => {
                first_login = false;
                wait_for_login(pid);
            }
            Err(error) => eprintln!("init: cannot prepare or fork console login ({error})"),
        }
    }
}
