//! Change a user's login shell in `/etc/passwd`.

#![no_std]
#![no_main]

extern crate alloc;

use libsaeos::accounts::{self, Account, Accounts};
use libsaeos::errno::check;
use libsaeos::fs::FileType;
use libsaeos::io::File;
use libsaeos::prelude::*;
use libsaeos::{Args, entry, env, fs, io, password, process, raw, tty};

entry!(main);

const PASSWD: &str = "/etc/passwd";
const PASSWD_NEW: &str = "/etc/passwd.new";
const PASSWD_LOCK: &str = "/etc/passwd.lock";
const SHADOW: &str = "/etc/shadow";
const O_EXCL: u64 = 0o200;
const INPUT_CAPACITY: usize = 256 + 2;

fn usage() {
    println!("usage: chsh [-s SHELL] [USER]");
    println!("       chsh -l");
    println!();
    println!("Options:");
    println!("  -s, --shell SHELL   specify login shell");
    println!("  -l, --list-shells   print shells listed in /etc/shells");
    println!("  -h, --help          display this help and exit");
}

struct LockGuard;

impl LockGuard {
    fn acquire() -> Result<Self> {
        let fd = check(unsafe {
            raw::syscall3(
                raw::nr::OPEN,
                c"/etc/passwd.lock".as_ptr() as u64,
                raw::O_WRONLY | raw::O_CREAT | O_EXCL,
                0o600,
            )
        })? as u32;
        raw::close(fd);
        Ok(Self)
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(PASSWD_LOCK);
    }
}

fn read_line(buffer: &mut [u8; INPUT_CAPACITY]) -> Result<Option<&[u8]>> {
    let mut len = 0;
    loop {
        if len == buffer.len() {
            return Ok(None);
        }
        let count = check(raw::read(0, &mut buffer[len..len + 1]))? as usize;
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

fn verify_caller_password(username: &str) -> Result<bool> {
    let shadow = read_shadow()?;
    let saved_tty = tty::Termios::get(0).ok();
    if let Some(saved) = saved_tty {
        let _ = saved.with_echo(false).set_flushing(0);
    }
    print!("Password: ");
    io::flush();

    let mut buffer = password::SecretArray([0u8; INPUT_CAPACITY]);
    let line = read_line(&mut buffer.0);
    if let Some(saved) = saved_tty {
        let _ = saved.set_flushing(0);
        println!();
    }
    let secret = match line {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(false),
        Err(error) => return Err(error),
    };
    let record = password::shadow_record(&shadow, username);
    Ok(password::verify(record, secret))
}

fn check_executable(path: &str) -> Result<()> {
    let meta = fs::metadata(path)?;
    if meta.file_type != FileType::File || meta.mode & 0o111 == 0 {
        return Err(Errno::EACCES);
    }
    Ok(())
}

fn list_shells() -> i32 {
    match accounts::load_shells() {
        Ok(shells) => {
            for shell in shells {
                println!("{shell}");
            }
            0
        }
        Err(error) => coreutils::report("chsh", "/etc/shells", error),
    }
}

fn prompt_shell(target: &Account) -> Option<String> {
    println!("Changing shell for {}.", target.name);
    print!("New shell [{}]: ", target.shell);
    io::flush();
    let mut buf = [0u8; INPUT_CAPACITY];
    let bytes = match read_line(&mut buf) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return None,
        Err(error) => {
            eprintln!("chsh: cannot read input ({error})");
            return None;
        }
    };
    let text = match core::str::from_utf8(bytes) {
        Ok(text) => text.trim(),
        Err(_) => {
            eprintln!("chsh: invalid UTF-8 input");
            return None;
        }
    };
    if text.is_empty() {
        Some(target.shell.clone())
    } else {
        Some(text.to_string())
    }
}

fn write_passwd_atomic(updated: &str) -> Result<()> {
    let mut file = File::create(PASSWD_NEW)?;
    let write_res = (|| {
        file.write_all(updated.as_bytes())?;
        fs::chmod(PASSWD_NEW, 0o644)?;
        fs::chown(PASSWD_NEW, Some(0), Some(0))?;
        let _ = fs::fsync(file.fd() as i32);
        Ok(())
    })();
    drop(file);
    if let Err(error) = write_res {
        let _ = fs::remove_file(PASSWD_NEW);
        return Err(error);
    }
    if let Err(error) = fs::rename(PASSWD_NEW, PASSWD) {
        let _ = fs::remove_file(PASSWD_NEW);
        return Err(error);
    }
    Ok(())
}

fn main(_args: Args) -> i32 {
    let mut list_only = false;
    let mut shell_arg: Option<String> = None;
    let mut user_arg: Option<String> = None;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg {
            "-h" | "--help" => {
                usage();
                return 0;
            }
            "-l" | "--list-shells" => {
                list_only = true;
            }
            "-s" | "--shell" => {
                let Some(value) = args.next() else {
                    eprintln!("chsh: option '{arg}' requires an argument");
                    return 2;
                };
                shell_arg = Some(value.to_string());
            }
            _ if arg.starts_with("--shell=") => {
                shell_arg = Some(arg["--shell=".len()..].to_string());
            }
            _ if arg.starts_with("-s") && arg.len() > 2 => {
                shell_arg = Some(arg[2..].to_string());
            }
            _ if arg.starts_with('-') => {
                eprintln!("chsh: invalid option '{arg}'");
                return 2;
            }
            _ => {
                if user_arg.is_some() {
                    eprintln!("chsh: too many arguments");
                    return 2;
                }
                user_arg = Some(arg.to_string());
            }
        }
    }

    if list_only {
        return list_shells();
    }

    let real_uid = process::uid();
    let is_root = real_uid == 0;

    let accounts = match Accounts::load() {
        Ok(accounts) => accounts,
        Err(error) => return coreutils::report("chsh", PASSWD, error),
    };

    let target = match user_arg.as_deref() {
        Some(name) => match accounts.user(name) {
            Some(account) => account,
            None => {
                eprintln!("chsh: user '{name}' does not exist");
                return 1;
            }
        },
        None => match accounts.user_by_id(real_uid) {
            Some(account) => account,
            None => {
                eprintln!("chsh: unknown user ID {real_uid}");
                return 1;
            }
        },
    };

    if !is_root && target.uid != real_uid {
        eprintln!("chsh: you may not change the shell for '{}'", target.name);
        return 1;
    }

    let shells = accounts::load_shells().ok();

    if !is_root {
        let Some(ref allowed) = shells else {
            eprintln!("chsh: cannot read /etc/shells");
            return 1;
        };
        if !allowed.iter().any(|s| s == &target.shell) {
            eprintln!("chsh: your shell '{}' is not in /etc/shells", target.shell);
            return 1;
        }
    }

    let new_shell = match shell_arg {
        Some(shell) => shell,
        None => match prompt_shell(target) {
            Some(shell) => shell,
            None => {
                println!("Shell not changed.");
                return 1;
            }
        },
    };

    if !new_shell.starts_with('/')
        || new_shell
            .bytes()
            .any(|b| matches!(b, 0 | b':' | b'\n' | b'\r'))
    {
        eprintln!("chsh: shell must be a full path name");
        return 1;
    }

    let in_etc_shells = shells
        .as_ref()
        .is_some_and(|allowed| allowed.iter().any(|s| s == &new_shell));

    if !is_root {
        if !in_etc_shells {
            eprintln!("chsh: '{new_shell}' is not listed in /etc/shells");
            return 1;
        }
        if let Err(error) = check_executable(&new_shell) {
            eprintln!("chsh: '{new_shell}' is not executable ({error})");
            return 1;
        }
    } else if !in_etc_shells {
        eprintln!("chsh: warning: '{new_shell}' is not listed in /etc/shells");
    }

    if new_shell == target.shell {
        println!("Shell not changed.");
        return 0;
    }

    if !is_root {
        match verify_caller_password(&target.name) {
            Ok(true) => {}
            Ok(false) => {
                eprintln!("chsh: authentication failed");
                return 1;
            }
            Err(error) => {
                eprintln!("chsh: cannot verify password ({error})");
                return 1;
            }
        }
    }

    if process::effective_uid() != 0 {
        eprintln!("chsh: requires root privileges (is /bin/chsh setuid root?)");
        return 1;
    }

    let _lock = match LockGuard::acquire() {
        Ok(lock) => lock,
        Err(error) => return coreutils::report("chsh", PASSWD_LOCK, error),
    };

    let current_passwd = match fs::read_to_string(PASSWD) {
        Ok(text) => text,
        Err(error) => return coreutils::report("chsh", PASSWD, error),
    };
    let updated_passwd = match accounts::replace_shell(&current_passwd, &target.name, &new_shell) {
        Ok(text) => text,
        Err(error) => return coreutils::report("chsh", PASSWD, error),
    };
    if let Err(error) = write_passwd_atomic(&updated_passwd) {
        return coreutils::report("chsh", PASSWD, error);
    }

    println!("Shell changed.");
    0
}
