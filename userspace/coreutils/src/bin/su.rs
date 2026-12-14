//! Switch user identity and run a shell or command.

#![no_std]
#![no_main]

extern crate alloc;

use libsaeos::accounts::{Account, Accounts};
use libsaeos::errno::check;
use libsaeos::fs::FileType;
use libsaeos::io::File;
use libsaeos::prelude::*;
use libsaeos::{Args, entry, env, fs, io, password, process, raw, time, tty};

entry!(main);

const SHADOW: &str = "/etc/shadow";
const INPUT_CAPACITY: usize = 256 + 2;

fn usage() {
    println!("usage: su [-] [-l] [-p|-m] [-s SHELL] [-c COMMAND] [USER]");
    println!();
    println!("Options:");
    println!("  -, -l, --login                start a login shell");
    println!("  -c, --command COMMAND         pass COMMAND to the shell with -c");
    println!("  -s, --shell SHELL             run SHELL instead of the account's shell");
    println!("  -p, -m, --preserve-environment  preserve current environment");
    println!("  -h, --help                    display this help and exit");
}

fn read_shadow() -> Result<String> {
    let mut file = File::open(SHADOW)?;
    let metadata = fs::metadata_fd(file.fd())?;
    if metadata.file_type != FileType::File
        || metadata.uid != 0
        || metadata.gid != 0
        || metadata.mode != 0o600
    {
        return Err(Errno::EPERM);
    }
    let mut records = Vec::new();
    file.read_to_end(&mut records)?;
    String::from_utf8(records).map_err(|_| Errno::EINVAL)
}

fn read_line_fd(fd: u32, buffer: &mut [u8; INPUT_CAPACITY]) -> Result<Option<&[u8]>> {
    let mut len = 0;
    loop {
        if len == buffer.len() {
            return Ok(None);
        }
        let count = check(raw::read(fd, &mut buffer[len..len + 1]))? as usize;
        if count == 0 {
            if len == 0 {
                return Ok(None);
            }
            return Ok(Some(&buffer[..len]));
        }
        if buffer[len] == b'\n' {
            return Ok(Some(&buffer[..len]));
        }
        len += 1;
    }
}

fn authenticate(target: &Account) -> Result<bool> {
    let shadow = read_shadow()?;
    let tty_file = File::open("/dev/tty").ok();
    let input_fd = tty_file.as_ref().map_or(0, File::fd);
    let saved_tty = tty::Termios::get(input_fd).ok();
    if let Some(saved) = saved_tty {
        let _ = saved.with_echo(false).set_flushing(input_fd);
    }
    eprint!("Password: ");
    io::flush();

    let mut buffer = password::SecretArray([0u8; INPUT_CAPACITY]);
    let line = read_line_fd(input_fd, &mut buffer.0);
    if let Some(saved) = saved_tty {
        let _ = saved.set_flushing(input_fd);
        eprintln!();
    }
    let secret = match line {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(false),
        Err(error) => return Err(error),
    };
    let record = password::shadow_record(&shadow, &target.name);
    Ok(password::verify(record, secret))
}

fn build_environment(target: &Account, login: bool, preserve_env: bool) -> Vec<String> {
    let term = env::var("TERM").unwrap_or("linux");
    if login {
        let default_path = if target.uid == 0 {
            "/sbin:/bin"
        } else {
            "/bin:/sbin"
        };
        return alloc::vec![
            format!("HOME={}", target.home),
            format!("USER={}", target.name),
            format!("LOGNAME={}", target.name),
            format!("SHELL={}", target.shell),
            format!("PATH={default_path}"),
            format!("TERM={term}"),
        ];
    }

    let mut result = Vec::new();
    let mut has_path = false;
    let mut has_term = false;
    for (key, value) in env::vars() {
        // Strip dynamic-linker controls on privilege transitions.
        if key.starts_with("LD_") {
            continue;
        }
        if !preserve_env && matches!(key, "HOME" | "USER" | "LOGNAME" | "SHELL") {
            continue;
        }
        if key == "PATH" {
            has_path = true;
        }
        if key == "TERM" {
            has_term = true;
        }
        result.push(format!("{key}={value}"));
    }
    if !preserve_env {
        result.push(format!("HOME={}", target.home));
        result.push(format!("USER={}", target.name));
        result.push(format!("LOGNAME={}", target.name));
        result.push(format!("SHELL={}", target.shell));
    }
    if !has_path {
        result.push("PATH=/bin:/sbin".to_string());
    }
    if !has_term {
        result.push(format!("TERM={term}"));
    }
    result
}

fn main(_args: Args) -> i32 {
    let mut login = false;
    let mut preserve_env = false;
    let mut command: Option<String> = None;
    let mut shell_override: Option<String> = None;
    let mut user_arg: Option<String> = None;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg {
            "-h" | "--help" => {
                usage();
                return 0;
            }
            "-" | "-l" | "--login" => login = true,
            "-p" | "-m" | "--preserve-environment" => preserve_env = true,
            "-c" | "--command" => {
                let Some(value) = args.next() else {
                    eprintln!("su: option '{arg}' requires an argument");
                    return 2;
                };
                command = Some(value.to_string());
            }
            "-s" | "--shell" => {
                let Some(value) = args.next() else {
                    eprintln!("su: option '{arg}' requires an argument");
                    return 2;
                };
                shell_override = Some(value.to_string());
            }
            _ if arg.starts_with("--command=") => {
                command = Some(arg["--command=".len()..].to_string());
            }
            _ if arg.starts_with("--shell=") => {
                shell_override = Some(arg["--shell=".len()..].to_string());
            }
            "--" => {
                if let Some(rest) = args.next() {
                    if user_arg.is_some() {
                        eprintln!("su: too many arguments");
                        return 2;
                    }
                    user_arg = Some(rest.to_string());
                }
                if args.next().is_some() {
                    eprintln!("su: too many arguments");
                    return 2;
                }
                break;
            }
            _ if arg.starts_with('-') => {
                eprintln!("su: invalid option '{arg}'");
                return 2;
            }
            _ => {
                if user_arg.is_some() {
                    eprintln!("su: too many arguments");
                    return 2;
                }
                user_arg = Some(arg.to_string());
            }
        }
    }

    if login && preserve_env {
        eprintln!("su: options --login and --preserve-environment are mutually exclusive");
        return 2;
    }

    if process::effective_uid() != 0 {
        eprintln!("su: must be installed setuid root");
        return 1;
    }

    let accounts = match Accounts::load() {
        Ok(accounts) => accounts,
        Err(error) => return coreutils::report("su", "/etc/passwd", error),
    };

    let target_name = user_arg.as_deref().unwrap_or("root");
    let Some(target) = accounts.user(target_name) else {
        eprintln!("su: user '{target_name}' does not exist");
        return 1;
    };

    if accounts.group_by_id(target.gid).is_none() {
        eprintln!(
            "su: account '{}' has unknown primary GID {}",
            target.name, target.gid
        );
        return 1;
    }

    let real_uid = process::uid();
    if real_uid != 0 {
        match authenticate(target) {
            Ok(true) => {}
            Ok(false) => {
                eprintln!("su: Authentication failure");
                time::sleep(time::NANOS_PER_SECOND);
                return 1;
            }
            Err(error) => {
                eprintln!("su: cannot authenticate ({error})");
                return 1;
            }
        }
    }

    let shell_path = match shell_override.as_deref() {
        Some(path) => path,
        None => target.shell.as_str(),
    };

    let groups = accounts.supplementary_groups(target);
    if let Err(error) = process::set_groups(&groups) {
        return coreutils::report("su", "setgroups", error);
    }
    if let Err(error) = process::set_gid(target.gid) {
        return coreutils::report("su", "setgid", error);
    }
    if let Err(error) = process::set_uid(target.uid) {
        return coreutils::report("su", "setuid", error);
    }

    if login && let Err(error) = process::set_current_dir(&target.home) {
        eprintln!(
            "su: warning: cannot change directory to {}: {error}",
            target.home
        );
    }

    let env_owned = build_environment(target, login, preserve_env);
    let env_refs: Vec<&str> = env_owned.iter().map(String::as_str).collect();

    let shell_name = shell_path.rsplit('/').next().unwrap_or("sh");
    let argv0 = if login {
        format!("-{shell_name}")
    } else {
        shell_name.to_string()
    };

    let error = match command.as_deref() {
        Some(cmd) => process::exec(shell_path, &[&argv0, "-c", cmd], &env_refs),
        None => process::exec(shell_path, &[&argv0], &env_refs),
    };
    coreutils::report("su", shell_path, error)
}
