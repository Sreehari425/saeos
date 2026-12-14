//! `/bin/sh`, the SaeOS shell.
//!
//! ```text
//! sh              interactive: prompt `saeos:CWD$ `, one line at a time
//! sh FILE         run a script
//! sh -c COMMAND   run one command line
//! ```
//!
//! Each line is parsed by `parse.rs` (quotes, `$VAR`, `$?`, `>`, `>>`,
//! `<`, `;`). Builtins: `cd`, `pwd`, `echo`, `export`, `unset`, `exit`,
//! `logout`, `help`. Anything else is looked up in `PATH` and run with `fork` +
//! `execve` + `wait4`; its redirections are applied in the child with
//! `dup2`. The exit status is the last command's (`$?`): its exit code,
//! 127 if not found, or 128 + the signal that killed it.

#![no_std]
#![no_main]

extern crate alloc;

mod line_edit;
mod parse;

use alloc::collections::BTreeMap;
use libsaeos::fs::FileType;
use libsaeos::io::File;
use libsaeos::prelude::*;
use libsaeos::process::{self, Fork};
use libsaeos::signal::{
    self, Disposition, SIGCONT, SIGINT, SIGQUIT, SIGTSTP, SIGTTIN, SIGTTOU, SignalSet,
};
use libsaeos::{Args, entry, env, fs, io, raw, tty};
use line_edit::{EditEvent, History, LineEditor};
use parse::{Command, RedirectKind};

entry!(main);

struct JobEntry {
    id: usize,
    pgid: u64,
    command: String,
    stopped: bool,
}

struct Shell {
    variables: BTreeMap<String, String>,
    status: i32,
    foreground: Option<i32>,
    history: History,
    jobs: Vec<JobEntry>,
    next_job_id: usize,
    /// Exit status requested by `exit` or `logout`.
    exit: Option<i32>,
}

const HELP: &str = "\
builtins: cd [DIR], pwd, echo [-n] ARGS, export NAME=VALUE, unset NAME,
          jobs, fg [%N], bg [%N], exit [CODE], logout [CODE], help
programs in $PATH run with fork + exec; redirect with > >> <, chain with ;
quote with '...' or \"...\"; $NAME and $? expand
";

fn main(_args: Args) -> i32 {
    let arguments: Vec<&str> = env::args().collect();
    let mut shell = Shell {
        variables: env::vars()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
        status: 0,
        foreground: None,
        history: History::new(),
        jobs: Vec::new(),
        next_job_id: 1,
        exit: None,
    };
    match arguments.get(1).copied() {
        Some("-c") => match arguments.get(2) {
            Some(line) => shell.run_line(line),
            None => {
                eprintln!("sh: -c needs a command");
                return 2;
            }
        },
        Some(path) => match fs::read_to_string(path) {
            Ok(script) => {
                for line in script.lines() {
                    shell.run_line(line);
                    if shell.exit.is_some() {
                        break;
                    }
                }
            }
            Err(error) => {
                eprintln!("sh: {path}: {error}");
                return 127;
            }
        },
        None => shell.interactive(),
    }
    shell.exit.unwrap_or(shell.status)
}

/// Whether fd 0 is a terminal.
fn stdin_is_terminal() -> bool {
    let mut size = [0u16; 4];
    raw::ioctl(0, raw::TIOCGWINSZ, size.as_mut_ptr() as u64) == 0
}

fn signal_name(signal: i32) -> &'static str {
    match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        5 => "SIGTRAP",
        7 => "SIGBUS",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        15 => "SIGTERM",
        19 => "SIGSTOP",
        20 => "SIGTSTP",
        _ => "a signal",
    }
}

fn ignore_job_signals(ignore: bool) {
    let disp = if ignore {
        Disposition::Ignore
    } else {
        Disposition::Default
    };
    for sig in [SIGINT, SIGQUIT, SIGTSTP, SIGTTIN, SIGTTOU] {
        let _ = signal::set_action(sig, disp, SignalSet::EMPTY);
    }
}

impl Shell {
    fn read_interactive_line(
        &mut self,
        prompt: &str,
    ) -> core::result::Result<Option<String>, Errno> {
        let saved = match tty::Termios::get(0) {
            Ok(t) => t,
            Err(_) => {
                // Fallback to canonical read if TCGETS is unavailable.
                let mut line = String::new();
                return match io::stdin_read_line(&mut line) {
                    Ok(0) => Ok(None),
                    Ok(_) => Ok(Some(line)),
                    Err(e) => Err(e),
                };
            }
        };
        let edit_mode = saved
            .with_input_flags(saved.input_flags() & !(tty::ICRNL | tty::IXON))
            .with_local_flags(
                saved.local_flags() & !(tty::ICANON | tty::ECHO | tty::ISIG | tty::IEXTEN),
            )
            .with_read_timing(1, 0);
        if edit_mode.set(0).is_err() {
            let mut line = String::new();
            return match io::stdin_read_line(&mut line) {
                Ok(0) => Ok(None),
                Ok(_) => Ok(Some(line)),
                Err(e) => Err(e),
            };
        }

        let mut editor = LineEditor::new(prompt.to_string());
        let mut out = Vec::new();
        let mut buf = [0u8; 32];
        let result = loop {
            let n = raw::read(0, &mut buf);
            if n < 0 {
                let err = Errno((-n) as i32);
                if err == Errno::EINTR {
                    break Err(Errno::EINTR);
                }
                break Err(err);
            }
            if n == 0 {
                break Ok(None);
            }
            let mut done = None;
            for &byte in &buf[..n as usize] {
                out.clear();
                let event = editor.feed(byte, &self.history, &mut out);
                if !out.is_empty() {
                    let _ = io::write_all(1, &out);
                }
                match event {
                    EditEvent::Continue => {}
                    EditEvent::Submit(line) => {
                        done = Some(Ok(Some(line)));
                        break;
                    }
                    EditEvent::Interrupted => {
                        done = Some(Err(Errno::EINTR));
                        break;
                    }
                    EditEvent::Eof => {
                        done = Some(Ok(None));
                        break;
                    }
                }
            }
            if let Some(res) = done {
                break res;
            }
        };

        let _ = saved.set(0);
        result
    }

    fn interactive(&mut self) {
        let prompt = stdin_is_terminal();
        if let Ok(group) = tty::foreground_group(0)
            && process::getpgid(0) == Ok(group)
        {
            if let Err(error) = process::ignore_sigint(true) {
                eprintln!("sh: preparing the terminal ({error})");
                self.status = 1;
                return;
            }
            ignore_job_signals(true);
            self.foreground = Some(group);
        }
        loop {
            self.reap_background_jobs();
            if prompt {
                let cwd = process::current_dir().unwrap_or_else(|_| "?".to_string());
                let prompt_str = format!("saeos:{cwd}$ ");
                print!("{prompt_str}");
                io::flush();
                match self.read_interactive_line(&prompt_str) {
                    Ok(None) => {
                        println!();
                        return;
                    }
                    Ok(Some(line)) => {
                        self.history.push(&line);
                        self.run_line(&line);
                    }
                    Err(Errno::EINTR) => self.status = 130,
                    Err(error) => {
                        eprintln!("sh: reading input: {error}");
                        return;
                    }
                }
            } else {
                let mut line = String::new();
                match io::stdin_read_line(&mut line) {
                    Ok(0) => return,
                    Ok(_) => self.run_line(&line),
                    Err(Errno::EINTR) => self.status = 130,
                    Err(error) => {
                        eprintln!("sh: reading input: {error}");
                        return;
                    }
                }
            }
            if self.exit.is_some() {
                return;
            }
        }
    }

    fn reap_background_jobs(&mut self) {
        while let Ok(Some((pid, status))) = process::wait_options(
            -1,
            process::WNOHANG | process::WUNTRACED | process::WCONTINUED,
        ) {
            if status.stopped().is_some() {
                if let Some(job) = self.jobs.iter_mut().find(|j| j.pgid == pid) {
                    job.stopped = true;
                }
            } else if status.continued() {
                if let Some(job) = self.jobs.iter_mut().find(|j| j.pgid == pid) {
                    job.stopped = false;
                }
            } else {
                self.jobs.retain(|j| j.pgid != pid);
            }
        }
    }

    fn run_line(&mut self, line: &str) {
        let status = self.status;
        let lookup = |name: &str| -> Option<String> {
            match name {
                "?" => Some(status.to_string()),
                name => self.variables.get(name).cloned(),
            }
        };
        let commands = match parse::parse(line, &lookup) {
            Ok(commands) => commands,
            Err(error) => {
                eprintln!("sh: {}", error.message());
                self.status = 2;
                return;
            }
        };
        for command in commands {
            self.status = self.run(&command);
            if self.exit.is_some() {
                return;
            }
        }
    }

    fn run(&mut self, command: &Command) -> i32 {
        let Some(name) = command.words.first() else {
            // Only redirections: `> file` creates (or truncates) the file.
            return match self.open_output(command) {
                Ok(_) => 0,
                Err(()) => 1,
            };
        };
        let arguments = &command.words[1..];
        match name.as_str() {
            "cd" => {
                let target = arguments
                    .first()
                    .cloned()
                    .or_else(|| self.variables.get("HOME").cloned())
                    .unwrap_or_else(|| "/".to_string());
                match process::set_current_dir(&target) {
                    Ok(()) => 0,
                    Err(error) => {
                        eprintln!("sh: cd: {target}: {error}");
                        1
                    }
                }
            }
            "exit" | "logout" => {
                let code = match arguments.first() {
                    None => self.status,
                    Some(code) => code.parse().unwrap_or(2),
                };
                self.exit = Some(code);
                code
            }
            "export" => {
                for assignment in arguments {
                    match assignment.split_once('=') {
                        Some((name, value)) => {
                            self.variables.insert(name.to_string(), value.to_string());
                        }
                        // `export NAME` keeps a variable as it is.
                        None => {
                            self.variables.entry(assignment.clone()).or_default();
                        }
                    }
                }
                0
            }
            "unset" => {
                for name in arguments {
                    self.variables.remove(name);
                }
                0
            }
            "jobs" => {
                self.reap_background_jobs();
                for job in &self.jobs {
                    let state = if job.stopped { "Stopped" } else { "Running" };
                    println!("[{}]+ {:10} {}", job.id, state, job.command);
                }
                0
            }
            "fg" => self.resume_job(arguments.first().map(String::as_str), true),
            "bg" => self.resume_job(arguments.first().map(String::as_str), false),
            "echo" | "pwd" | "help" => self.output_builtin(command),
            _ => self.run_program(command),
        }
    }

    /// The last `>`/`>>` target, opened; `None` means stdout.
    fn open_output(&self, command: &Command) -> core::result::Result<Option<File>, ()> {
        let mut output = None;
        for redirect in &command.redirects {
            let opened = match redirect.kind {
                RedirectKind::Output => File::create(&redirect.target),
                RedirectKind::Append => File::append(&redirect.target),
                RedirectKind::Input => continue,
            };
            match opened {
                Ok(file) => output = Some(file),
                Err(error) => {
                    eprintln!("sh: {}: {error}", redirect.target);
                    return Err(());
                }
            }
        }
        Ok(output)
    }

    /// Builtins that only print: run in the shell, writing to the
    /// redirection target if there is one.
    fn output_builtin(&self, command: &Command) -> i32 {
        let Ok(mut output) = self.open_output(command) else {
            return 1;
        };
        let arguments = &command.words[1..];
        let text = match command.words[0].as_str() {
            "echo" => {
                let (newline, words) = match arguments.first().map(String::as_str) {
                    Some("-n") => (false, &arguments[1..]),
                    _ => (true, arguments),
                };
                let mut text = words.join(" ");
                if newline {
                    text.push('\n');
                }
                text
            }
            "pwd" => match process::current_dir() {
                Ok(cwd) => format!("{cwd}\n"),
                Err(error) => {
                    eprintln!("sh: pwd: {error}");
                    return 1;
                }
            },
            _ => HELP.to_string(),
        };
        let written = match output.as_mut() {
            Some(file) => file.write_all(text.as_bytes()),
            None => {
                print!("{text}");
                Ok(())
            }
        };
        if written.is_err() { 1 } else { 0 }
    }

    /// `name` as a path to run: as given if it has a `/`, else the first
    /// match in `PATH`.
    fn find_program(&self, name: &str) -> Option<String> {
        let is_program = |path: &str| {
            fs::metadata(path).is_ok_and(|metadata| metadata.file_type == FileType::File)
        };
        if name.contains('/') {
            return is_program(name).then(|| name.to_string());
        }
        let path = self
            .variables
            .get("PATH")
            .map_or("/bin:/sbin", String::as_str);
        path.split(':')
            .filter(|directory| !directory.is_empty())
            .map(|directory| format!("{}/{name}", directory.trim_end_matches('/')))
            .find(|candidate| is_program(candidate))
    }

    fn run_program(&mut self, command: &Command) -> i32 {
        let name = &command.words[0];
        let Some(path) = self.find_program(name) else {
            eprintln!("sh: {name}: not found");
            return 127;
        };
        let environment: Vec<String> = self
            .variables
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let display_cmd = command.words.join(" ");
        match process::fork() {
            Ok(Fork::Child) => {
                if self.foreground.is_some() {
                    ignore_job_signals(false);
                    if let Err(error) = process::setpgid(0, 0)
                        .and_then(|()| tty::set_foreground_group(0, process::id() as i32))
                    {
                        eprintln!("sh: {name}: preparing the foreground ({error})");
                        process::exit(1);
                    }
                }
                if redirect_child(command).is_err() {
                    process::exit(1);
                }
                let arguments: Vec<&str> = command.words.iter().map(String::as_str).collect();
                let environment: Vec<&str> = environment.iter().map(String::as_str).collect();
                let error = process::exec(&path, &arguments, &environment);
                eprintln!("sh: {name}: {error}");
                process::exit(126)
            }
            Ok(Fork::Parent(child)) => self.wait_for_program(name, &display_cmd, child),
            Err(error) => {
                eprintln!("sh: fork: {error}");
                1
            }
        }
    }

    fn resume_job(&mut self, spec: Option<&str>, foreground: bool) -> i32 {
        self.reap_background_jobs();
        let index = match spec {
            None => self.jobs.len().checked_sub(1),
            Some(s) => {
                let num = s.strip_prefix('%').unwrap_or(s).parse::<usize>().ok();
                num.and_then(|id| self.jobs.iter().position(|j| j.id == id))
            }
        };
        let Some(index) = index else {
            eprintln!("sh: no such job");
            return 1;
        };
        let pgid = self.jobs[index].pgid;
        let cmd = self.jobs[index].command.clone();
        self.jobs[index].stopped = false;
        if foreground {
            if self.foreground.is_some() {
                let _ = tty::set_foreground_group(0, pgid as i32);
            }
            println!("{cmd}");
            let _ = process::kill(-(pgid as i64), SIGCONT);
            self.jobs.remove(index);
            let name = cmd.split_whitespace().next().unwrap_or(&cmd);
            self.wait_for_program(name, &cmd, pgid)
        } else {
            let id = self.jobs[index].id;
            println!("[{id}]+ {cmd} &");
            let _ = process::kill(-(pgid as i64), SIGCONT);
            0
        }
    }

    fn wait_for_program(&mut self, name: &str, display_cmd: &str, child: u64) -> i32 {
        let status = process::wait_options(child as i64, process::WUNTRACED);
        if let Some(group) = self.foreground
            && let Err(error) = tty::set_foreground_group(0, group)
        {
            eprintln!("sh: restoring the foreground ({error})");
            return 1;
        }
        match status {
            Ok(Some((_, status))) => {
                if let Some(sig) = status.stopped() {
                    let id = self.next_job_id;
                    self.next_job_id += 1;
                    self.jobs.push(JobEntry {
                        id,
                        pgid: child,
                        command: display_cmd.to_string(),
                        stopped: true,
                    });
                    eprintln!("\n[{id}]+ Stopped                 {display_cmd}");
                    return 128 + sig;
                }
                match (status.code(), status.signal()) {
                    (Some(code), _) => code,
                    (None, Some(signal)) => {
                        eprintln!("sh: {name}: killed by {}", signal_name(signal));
                        128 + signal
                    }
                    (None, None) => 1,
                }
            }
            Ok(None) => 0,
            Err(error) => {
                eprintln!("sh: wait: {error}");
                1
            }
        }
    }
}

/// In the child, before exec: point stdin/stdout at the redirection files.
fn redirect_child(command: &Command) -> core::result::Result<(), ()> {
    for redirect in &command.redirects {
        let (file, target_fd) = match redirect.kind {
            RedirectKind::Output => (File::create(&redirect.target), 1),
            RedirectKind::Append => (File::append(&redirect.target), 1),
            RedirectKind::Input => (File::open(&redirect.target), 0),
        };
        let file = file.map_err(|error| eprintln!("sh: {}: {error}", redirect.target))?;
        if raw::dup2(file.fd(), target_fd) < 0 {
            eprintln!("sh: {}: cannot redirect", redirect.target);
            return Err(());
        }
        // `file` closes its own descriptor; the dup stays.
    }
    Ok(())
}
