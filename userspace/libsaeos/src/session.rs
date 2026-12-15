//! Start a shell for an account selected by the caller's authentication policy.

use crate::accounts::Account;
use crate::errno::{Errno, Result, check};
use crate::{env, fs, process, raw, tty};
use alloc::{format, string::String};

/// Use one open terminal for standard input, output, and error.
pub fn install_stdio(terminal: u32) -> Result<()> {
    for destination in 0..=2 {
        check(raw::dup2(terminal, destination))?;
    }
    Ok(())
}

/// Become the controlling session leader and keep only the terminal's stdio.
pub fn prepare_terminal(terminal: u32) -> Result<()> {
    attach_terminal(terminal)?;
    close_extra(None)
}

fn attach_terminal(terminal: u32) -> Result<()> {
    process::setsid()?;
    tty::attach_controlling(terminal)?;
    install_stdio(terminal)
}

fn close_extra(status_fd: Option<u32>) -> Result<()> {
    if let Some(fd) = status_fd {
        if fd < 3 || !crate::descriptor::close_on_exec(fd)? {
            return Err(Errno::EINVAL);
        }
        if fd > 3 {
            check(raw::close_range(3, fd - 1))?;
        }
        check(raw::close_range(fd + 1, u32::MAX))?;
    } else {
        check(raw::close_range(3, u32::MAX))?;
    }
    Ok(())
}

/// Check that the caller leads the session and all of stdio is on its TTY.
pub fn check_prepared_terminal() -> Result<()> {
    let pid = process::id() as i32;
    if process::getsid(0)? != pid {
        return Err(Errno::ENOTTY);
    }
    for fd in 0..=2 {
        if tty::foreground_group(fd)? != pid {
            return Err(Errno::ENOTTY);
        }
    }
    Ok(())
}

/// Create a terminal session and replace this process with the account's shell.
/// The caller must have authenticated the account.
pub fn exec_shell(account: &Account, groups: &[u32], terminal: u32, term: &str) -> Result<()> {
    prepare_terminal(terminal)?;
    exec_prepared_shell(account, groups, term)
}

/// Start a shell while keeping one close-on-exec descriptor for startup errors.
pub fn exec_shell_with_status(
    account: &Account,
    groups: &[u32],
    terminal: u32,
    term: &str,
    status_fd: u32,
) -> Result<()> {
    attach_terminal(terminal)?;
    launch(account, groups, term, Some(status_fd))
}

/// Start the authenticated account's shell in an already prepared session.
pub fn exec_prepared_shell(account: &Account, groups: &[u32], term: &str) -> Result<()> {
    launch(account, groups, term, None)
}

// The desktop image supplies root-owned parents. Only login creates the
// per-user directory, which may already serve a different VT of this user.
fn desktop_runtime(account: &Account) -> Result<Option<String>> {
    match fs::metadata("/etc/saeos/desktop") {
        Err(Errno::ENOENT) => return Ok(None),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    for parent in ["/run", "/run/user"] {
        let meta = fs::metadata(parent)?;
        if meta.file_type != fs::FileType::Directory || meta.uid != 0 || meta.mode & 0o022 != 0 {
            return Err(Errno::EACCES);
        }
    }
    let path = format!("/run/user/{}", account.uid);
    match check(raw::mkdir(&crate::io::c_path(&path)?, 0o700)) {
        Ok(_) => fs::chown(&path, Some(account.uid), Some(account.gid))?,
        Err(Errno::EEXIST) => {}
        Err(error) => return Err(error),
    }
    let meta = fs::metadata(&path)?;
    if meta.file_type != fs::FileType::Directory || meta.uid != account.uid || meta.mode != 0o700 {
        return Err(Errno::EACCES);
    }
    Ok(Some(path))
}

fn launch(account: &Account, groups: &[u32], term: &str, status_fd: Option<u32>) -> Result<()> {
    check_prepared_terminal()?;
    process::ignore_sigint(false)?;
    close_extra(status_fd)?;
    let runtime = desktop_runtime(account)?;
    process::set_groups(groups)?;
    process::set_gid(account.gid)?;
    process::set_uid(account.uid)?;
    process::set_current_dir(&account.home)?;

    let mut search_path = format!("PATH={}", env::var("PATH").unwrap_or("/bin:/sbin"));
    if runtime.is_some() {
        search_path.push_str(":/usr/bin");
    }
    let mut environment = alloc::vec![
        format!("HOME={}", account.home),
        format!("USER={}", account.name),
        format!("LOGNAME={}", account.name),
        format!("SHELL={}", account.shell),
        search_path,
        format!("TERM={term}"),
    ];
    if let Some(path) = runtime {
        environment.push(format!("XDG_RUNTIME_DIR={path}"));
        environment.push(String::from("LANG=C.UTF-8"));
    }
    let environment: alloc::vec::Vec<_> = environment.iter().map(String::as_str).collect();
    let shell_name = account.shell.rsplit('/').next().unwrap_or("sh");
    let login_name = format!("-{shell_name}");
    Err(process::exec(&account.shell, &[&login_name], &environment))
}
