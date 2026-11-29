//! Authenticate an account and start its shell on the inherited terminal.

#![no_std]
#![no_main]

extern crate alloc;

mod password;

use libsaeos::accounts::{Account, Accounts};
use libsaeos::errno::check;
use libsaeos::fs::FileType;
use libsaeos::io::File;
use libsaeos::prelude::*;
use libsaeos::{Args, entry, env, fs, process, raw, session, time, tty};
use zeroize::Zeroizing;

entry!(main);

const CONSOLE_USER: &str = "/etc/saeos/console-user";
const SHADOW: &str = "/etc/shadow";
const INPUT_CAPACITY: usize = 256 + 2; // Terminator and space to detect overflow.

enum LoginError {
    Rejected,
    Setup(String),
}

fn start_shell(
    accounts: &Accounts,
    account: &Account,
    prepared: bool,
) -> core::result::Result<(), String> {
    let term = env::var("TERM").unwrap_or("linux");
    let groups = accounts.supplementary_groups(account);
    let result = if prepared {
        session::exec_prepared_shell(account, &groups, term)
    } else {
        session::exec_shell(account, &groups, 0, term)
    };
    result.map_err(|error| format!("cannot start shell for {:?} ({error})", account.name))
}

fn load_accounts() -> core::result::Result<Accounts, String> {
    Accounts::load().map_err(|error| format!("cannot load accounts and groups ({error})"))
}

fn autologin(prepared: bool) -> core::result::Result<(), String> {
    let name = fs::read_to_string(CONSOLE_USER)
        .map_err(|error| format!("cannot read {CONSOLE_USER} ({error})"))?;
    let name = name.trim();
    let accounts = load_accounts()?;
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
    start_shell(&accounts, account, prepared)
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

fn read_line(buffer: &mut [u8; INPUT_CAPACITY]) -> Result<Option<&[u8]>> {
    // The canonical console returns at most one record per read.
    let count = check(raw::read(0, buffer))? as usize;
    if count == buffer.len() {
        return Ok(None);
    }
    Ok(buffer[..count].strip_suffix(b"\n"))
}

fn read_password(buffer: &mut [u8; INPUT_CAPACITY]) -> Result<Option<&[u8]>> {
    let saved = tty::Termios::get(0)?;
    saved.with_echo(false).set_flushing(0)?;
    print!("Password: ");
    libsaeos::io::flush();
    let result = read_line(buffer);
    saved.set_flushing(0)?;
    println!();
    result
}

fn password_login(prepared: bool) -> core::result::Result<(), LoginError> {
    let accounts = load_accounts().map_err(LoginError::Setup)?;
    let shadow = read_shadow()
        .map_err(|error| LoginError::Setup(format!("cannot read {SHADOW} ({error})")))?;

    print!("login: ");
    libsaeos::io::flush();
    let mut username = [0; INPUT_CAPACITY];
    let username = read_line(&mut username).map_err(|_| LoginError::Rejected)?;
    let account = username
        .and_then(|bytes| core::str::from_utf8(bytes).ok())
        .and_then(|name| accounts.user(name))
        .filter(|account| account.uid != 0 && accounts.group_by_id(account.gid).is_some());

    // This scope wipes the input buffer before a successful exec can replace
    // the process and bypass Rust destructors.
    let verified = {
        let mut buffer = Zeroizing::new([0; INPUT_CAPACITY]);
        let secret = read_password(&mut buffer)
            .map_err(|error| match error {
                Errno::EINTR => LoginError::Rejected,
                _ => LoginError::Setup(format!("cannot read password ({error})")),
            })?
            .ok_or(LoginError::Rejected)?;
        let record = account.and_then(|account| password::shadow_record(&shadow, &account.name));
        password::verify(record, secret)
    };
    let account = account.filter(|_| verified).ok_or(LoginError::Rejected)?;
    start_shell(&accounts, account, prepared).map_err(LoginError::Setup)
}

fn main(args: Args) -> i32 {
    let prepared = args.count() == 3 && args.get(2) == Some(b"--prepared-terminal");
    let mode = match (args.count() == 2 || prepared, args.get(1)) {
        (true, Some(b"--autologin")) => "autologin",
        (true, Some(b"--password")) => "password",
        _ => {
            eprintln!("usage: login --autologin | --password [--prepared-terminal]");
            return 2;
        }
    };
    if process::uid() != 0 {
        eprintln!("login: {mode} requires UID 0");
        return 1;
    }

    if prepared && let Err(error) = session::check_prepared_terminal() {
        eprintln!("login: invalid controlling terminal ({error})");
        return 1;
    }

    let result = if mode == "password" {
        password_login(prepared)
    } else {
        autologin(prepared).map_err(LoginError::Setup)
    };
    match result {
        Err(LoginError::Rejected) => {
            if let Ok(settings) = tty::Termios::get(0) {
                let _ = settings.with_echo(true).set_flushing(0);
            }
            eprintln!("Login incorrect");
            time::sleep(time::NANOS_PER_SECOND);
        }
        Err(LoginError::Setup(error)) => eprintln!("login: {error}"),
        Ok(()) => {}
    }
    1
}
