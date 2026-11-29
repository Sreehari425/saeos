//! Exercise PTY syscalls and scheduling from ring 3.

use super::{fail, say, spawn, wait_for};
use alloc::{format, string::String, vec::Vec};
use libsaeos::accounts::{Account, Accounts};
use libsaeos::{
    O_RDWR, close, fs, io, killed_by, open, process, read, session, time, tty, wait4, write,
};

const PROMPT: &[u8] = b"saeos:/home/sae$ ";
const TEST_FAILURE: i32 = 145;

fn open_slave(path: &str) -> i64 {
    open(format!("{path}\0").as_bytes(), O_RDWR)
}

fn pair(owner: &Account) -> (u32, u32, String) {
    let master = tty::open_pty_master().expect("open PTY master");
    let number = tty::pty_number(master).expect("get PTY number");
    let path = format!("/dev/pts/{number}");
    if open_slave(&path) != -5 {
        fail(TEST_FAILURE, b"new PTY slave must be locked");
    }
    fs::chown(&path, Some(owner.uid), Some(owner.gid)).expect("assign PTY slave");
    tty::unlock_pty_slave(master).expect("unlock PTY slave");
    let slave = open_slave(&path);
    if slave < 0 {
        fail(TEST_FAILURE, b"open PTY slave");
    }
    (master, slave as u32, path)
}

fn until(master: u32, marker: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut buffer = [0; 128];
    while output.len() < 8192 {
        let count = read(master, &mut buffer);
        if count <= 0 {
            break;
        }
        output.extend_from_slice(&buffer[..count as usize]);
        if contains(&output, marker) {
            return output;
        }
    }
    libsaeos::eprintln!(
        "usertest: PTY expected {:?}, received {:?}",
        core::str::from_utf8(marker),
        core::str::from_utf8(&output)
    );
    fail(TEST_FAILURE, b"PTY output marker");
}

fn contains(output: &[u8], needle: &[u8]) -> bool {
    output.windows(needle.len()).any(|window| window == needle)
}

fn send(master: u32, input: &[u8]) {
    if io::write_all(master, input).is_err() {
        fail(TEST_FAILURE, b"write PTY input");
    }
}

fn launch(slave: u32, account: &Account, groups: &[u32]) -> i64 {
    spawn(|| {
        let error = session::exec_shell(account, groups, slave, "vt100");
        libsaeos::eprintln!("usertest: PTY session setup {error:?}");
        TEST_FAILURE
    })
}

pub(super) fn run() -> i32 {
    let accounts = Accounts::load().expect("read accounts");
    let account = accounts.user("sae").expect("sae account");
    let groups = accounts.supplementary_groups(account);
    let (master, slave, path) = pair(account);
    let (other_master, other_slave, _) = pair(account);

    let outsider = spawn(|| {
        process::set_uid(account.uid + 1).expect("switch to unrelated UID");
        if open_slave(&path) != -13 {
            fail(TEST_FAILURE, b"outside UID opened the PTY slave");
        }
        0
    });
    if wait_for(outsider, TEST_FAILURE) != 0 {
        fail(TEST_FAILURE, b"PTY permissions subprocess");
    }

    let shell = launch(slave, account, &groups);
    let other_shell = launch(other_slave, account, &groups);
    close(slave);
    close(other_slave);
    until(master, PROMPT);
    until(other_master, PROMPT);
    send(master, b"echo \"$USER $HOME\"\n");
    if !contains(&until(master, PROMPT), b"\r\nsae /home/sae\r\n") {
        fail(TEST_FAILURE, b"PTY shell environment and home");
    }
    send(master, b"export PTY_TEST=same-shell\n");
    until(master, PROMPT);

    send(other_master, b"/test/bin/usertest foreground pty-peer\n");
    until(other_master, b"foreground ready\r\n");
    send(master, b"/test/bin/usertest foreground sleep\n");
    until(master, b"foreground ready\r\n");
    time::sleep(50_000_000);
    send(master, b"\x03");
    let output = until(master, PROMPT);
    if !contains(&output, b"^C\r\n") || !contains(&output, b"killed by SIGINT") {
        fail(TEST_FAILURE, b"PTY foreground Ctrl-C");
    }
    send(master, b"echo \"$PTY_TEST $?\"\n");
    if !contains(&until(master, PROMPT), b"\r\nsame-shell 130\r\n") {
        fail(TEST_FAILURE, b"PTY shell identity and interrupt status");
    }

    send(other_master, b"peer-data\n");
    if !contains(&until(other_master, PROMPT), b"\r\npeer read OK\r\n") {
        fail(TEST_FAILURE, b"Ctrl-C reached a different PTY");
    }

    close(master);
    if killed_by(wait_for(shell, TEST_FAILURE)) != Some(1) {
        fail(TEST_FAILURE, b"idle shell did not receive SIGHUP");
    }
    send(other_master, b"/test/bin/usertest foreground spin\n");
    until(other_master, b"foreground ready\r\n");
    close(other_master);
    if killed_by(wait_for(other_shell, TEST_FAILURE)) != Some(1) {
        fail(
            TEST_FAILURE,
            b"shell waiting for a command did not receive SIGHUP",
        );
    }
    let mut status = 0;
    if wait4(-1, &mut status, 0) <= 0 || killed_by(status) != Some(1) {
        fail(TEST_FAILURE, b"foreground command did not receive SIGHUP");
    }

    final_close_on_exit(account);
    say(b"usertest: pty PASS\n");
    0
}

fn final_close_on_exit(account: &Account) {
    let (master, slave, path) = pair(account);
    let owner = spawn(|| {
        close(slave);
        let mut byte = [0; 1];
        if read(master, &mut byte) != 1 || byte != *b"x" {
            fail(TEST_FAILURE, b"PTY master did not get slave output");
        }
        0
    });
    close(master);
    if write(slave, b"x") != 1 || read(slave, &mut [0; 1]) != 0 {
        fail(
            TEST_FAILURE,
            b"PTY slave did not get EOF after master process exited",
        );
    }
    // The node must be gone even before the parent reaps the owner.
    if open_slave(&path) != -2 || write(slave, b"x") != -5 {
        fail(TEST_FAILURE, b"PTY slave survived master exit");
    }
    close(slave);
    if wait_for(owner, TEST_FAILURE) != 0 {
        fail(TEST_FAILURE, b"PTY master subprocess");
    }
}
