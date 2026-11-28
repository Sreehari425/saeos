//! Start a shell for an account selected by the caller's authentication policy.

use crate::accounts::Account;
use crate::errno::{Result, check};
use crate::{env, process, raw, tty};
use alloc::{format, string::String};

/// Use one open terminal for standard input, output, and error.
pub fn install_stdio(terminal: u32) -> Result<()> {
    for destination in 0..=2 {
        check(raw::dup2(terminal, destination))?;
    }
    Ok(())
}

/// Install the terminal and account credentials, then replace this process
/// with the configured shell. The caller must have authenticated the account.
pub fn exec_shell(account: &Account, groups: &[u32], terminal: u32, term: &str) -> Result<()> {
    process::setsid()?;
    tty::attach_controlling(terminal)?;
    install_stdio(terminal)?;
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
        format!("TERM={term}"),
    ];
    let environment = environment.each_ref().map(String::as_str);
    let shell_name = account.shell.rsplit('/').next().unwrap_or("sh");
    Err(process::exec(&account.shell, &[shell_name], &environment))
}
