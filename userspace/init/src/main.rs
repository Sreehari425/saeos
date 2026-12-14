//! PID 1 applies the local device policy and supervises terminal logins.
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

const GETTY: &str = "/bin/getty";
const CONSOLE: &str = "/dev/console";
const TERMINALS: [&str; 7] = [
    "/dev/ttyS0",
    "/dev/tty1",
    "/dev/tty2",
    "/dev/tty3",
    "/dev/tty4",
    "/dev/tty5",
    "/dev/tty6",
];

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
        if device
            .split('/')
            .any(|component| matches!(component, "" | "." | ".."))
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

#[derive(Clone, Copy)]
enum LoginMode {
    ConsolePolicy,
    Autologin,
    AutologinOnce,
    Password,
}

impl LoginMode {
    fn parse(mode: &str) -> Option<Self> {
        Some(match mode {
            "autologin" => Self::Autologin,
            "autologin-once" => Self::AutologinOnce,
            "password" => Self::Password,
            _ => return None,
        })
    }

    fn option(self, first_launch: bool) -> Result<&'static str> {
        let mode = match self {
            Self::ConsolePolicy => match fs::read_to_string("/etc/saeos/console-mode") {
                Ok(mode) => Self::parse(mode.trim()).ok_or(Errno::EINVAL)?,
                Err(Errno::ENOENT) => Self::Autologin,
                Err(error) => return Err(error),
            },
            mode => mode,
        };
        Ok(match mode {
            Self::Autologin => "--autologin",
            Self::AutologinOnce if first_launch => "--autologin",
            _ => "--password",
        })
    }
}

struct Service<'a> {
    path: &'a str,
    term: &'a str,
    mode: LoginMode,
    next_launch: u64,
    child: Option<u64>,
    first_launch: bool,
}

impl<'a> Service<'a> {
    fn new(path: &'a str, term: &'a str, mode: LoginMode) -> Self {
        Self {
            path,
            term,
            mode,
            next_launch: 0,
            child: None,
            first_launch: true,
        }
    }

    fn start(&mut self) -> Result<()> {
        let option = self.mode.option(self.first_launch)?;
        let terminal = File::open_read_write(self.path)?;
        tty::renew_console(terminal.fd())?;

        // Renewing the terminal behind /dev/console can invalidate PID 1's
        // current stdio. Refresh it without sending diagnostics to a peer.
        let console = File::open_read_write(CONSOLE)?;
        session::install_stdio(console.fd())?;
        drop(console);

        let fd = format!("{}", terminal.fd());
        match process::fork()? {
            Fork::Child => {
                let error = process::exec_inherit(GETTY, &["getty", &fd, self.term, option]);
                eprintln!("init: cannot start getty on {} ({error})", self.path);
                process::exit(1);
            }
            Fork::Parent(pid) => {
                self.first_launch = false;
                self.child = Some(pid);
                Ok(())
            }
        }
    }
}

fn load_services<'a>(config: &'a str, available: &[&str]) -> Vec<Service<'a>> {
    if available.is_empty() {
        return vec![Service::new(CONSOLE, "linux", LoginMode::ConsolePolicy)];
    }
    let mut services: Vec<Service<'_>> = Vec::new();
    let mut seen = [false; TERMINALS.len()];
    for (index, line) in config.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(path), Some(term), Some(mode)) = (fields.next(), fields.next(), fields.next())
        else {
            eprintln!("init: invalid /etc/saeos/ttys row {}", index + 1);
            continue;
        };
        let mode = if mode == "console-policy" {
            Some(LoginMode::ConsolePolicy)
        } else {
            LoginMode::parse(mode)
        };
        let terminal = TERMINALS.iter().position(|&device| device == path);
        let (Some(terminal), Some(mode), None) = (terminal, mode, fields.next()) else {
            eprintln!("init: invalid /etc/saeos/ttys row {}", index + 1);
            continue;
        };
        if seen[terminal] {
            eprintln!("init: duplicate terminal {path} in /etc/saeos/ttys");
            continue;
        }
        seen[terminal] = true;
        if available.contains(&path) {
            services.push(Service::new(path, term, mode));
        }
    }
    services
}

struct SshService {
    child: Option<u64>,
    next_launch: u64,
}

impl SshService {
    fn start(&mut self, now: u64) {
        self.next_launch = now.saturating_add(time::NANOS_PER_SECOND);
        match process::fork() {
            Ok(Fork::Child) => {
                let error = process::exec_inherit("/bin/sshd", &["sshd"]);
                eprintln!("init: cannot start sshd ({error})");
                process::exit(1);
            }
            Ok(Fork::Parent(pid)) => self.child = Some(pid),
            Err(error) => eprintln!("init: cannot fork sshd ({error})"),
        }
    }
}

fn child_exited(services: &mut [Service<'_>], ssh: &mut Option<SshService>, pid: u64) {
    if let Some(ssh) = ssh.as_mut().filter(|ssh| ssh.child == Some(pid)) {
        ssh.child = None;
    }

    if let Some(service) = services
        .iter_mut()
        .find(|service| service.child == Some(pid))
    {
        service.child = None;
    }
}

fn supervise(services: &mut [Service<'_>], mut ssh: Option<SshService>) -> ! {
    loop {
        while let Ok(Some((pid, _))) = process::try_wait(None) {
            child_exited(services, &mut ssh, pid);
        }

        for service in services
            .iter_mut()
            .filter(|service| service.child.is_none())
        {
            let now = time::now();
            if now >= service.next_launch {
                service.next_launch = now.saturating_add(time::NANOS_PER_SECOND);
                if let Err(error) = service.start() {
                    eprintln!("init: cannot start getty on {} ({error})", service.path);
                }
            }
        }

        let now = time::now();
        if let Some(ssh) = ssh
            .as_mut()
            .filter(|ssh| ssh.child.is_none() && now >= ssh.next_launch)
        {
            ssh.start(now);
        }
        if let Some(deadline) = services
            .iter()
            .filter(|service| service.child.is_none())
            .map(|service| service.next_launch)
            .chain(
                ssh.as_ref()
                    .filter(|ssh| ssh.child.is_none())
                    .map(|ssh| ssh.next_launch),
            )
            .min()
        {
            // Poll while a restart is scheduled so another child's exit
            // can be noticed without delaying it until this deadline.
            time::sleep_until(deadline.min(time::now().saturating_add(50_000_000)));
        } else {
            match process::wait(None) {
                Ok((pid, _)) => child_exited(services, &mut ssh, pid),
                Err(error) => {
                    if !services.is_empty() {
                        eprintln!("init: waiting for getty ({error})");
                    }
                    time::sleep(time::NANOS_PER_SECOND);
                }
            }
        }
    }
}

fn ensure_dir_all(path: &str) -> Result<()> {
    for (end, _) in path.match_indices('/') {
        if end != 0 {
            let _ = fs::create_dir(&path[..end]);
        }
    }
    match fs::create_dir(path) {
        Ok(()) | Err(Errno::EEXIST) => Ok(()),
        Err(err) => Err(err),
    }
}

fn mount_fstab() {
    let contents = match fs::read_to_string("/etc/fstab") {
        Ok(c) => c,
        Err(Errno::ENOENT) => return,
        Err(err) => {
            eprintln!("init: cannot read /etc/fstab ({err})");
            return;
        }
    };
    for entry in libsaeos::fstab::parse(&contents) {
        if entry.noauto {
            continue;
        }
        if let Err(err) = ensure_dir_all(&entry.target) {
            eprintln!("init: fstab: cannot create {} ({err})", entry.target);
            continue;
        }
        match fs::mount(&entry.source, &entry.target, &entry.fstype, entry.read_only) {
            Ok(()) => {
                if !entry.read_only && entry.target == "/mnt/virtio" {
                    let _ = fs::chown(&entry.target, Some(1000), Some(1000));
                    let _ = fs::chmod(&entry.target, 0o775);
                }
                println!(
                    "init: mounted {} ({}) on {}",
                    entry.source, entry.fstype, entry.target
                );
            }
            Err(Errno::EBUSY) => {}
            Err(err) => {
                if entry.nofail {
                    println!(
                        "init: fstab: skipped {} -> {} ({err})",
                        entry.source, entry.target
                    );
                } else {
                    eprintln!(
                        "init: fstab: failed to mount {} on {} ({err})",
                        entry.source, entry.target
                    );
                }
            }
        }
    }
}

fn main(_args: Args) -> i32 {
    println!("init: SaeOS userspace is up (pid {})", process::id());
    while let Err(error) = configure_devices() {
        eprintln!("init: device configuration failed ({error})");
        time::sleep(time::NANOS_PER_SECOND);
    }
    mount_fstab();
    if let Err(error) = libsaeos::sysctl::load("/etc/sysctl.conf", |line, key, error| {
        eprintln!("init: /etc/sysctl.conf:{line}: {key}: {error}");
    }) && error != Errno::ENOENT
    {
        eprintln!("init: sysctl configuration incomplete ({error}); continuing");
    }
    let available: Vec<_> = TERMINALS
        .into_iter()
        .filter(|path| fs::metadata(path).is_ok())
        .collect();
    let config = if available.is_empty() {
        String::new()
    } else {
        match fs::read_to_string("/etc/saeos/ttys") {
            Ok(config) => config,
            Err(error) => {
                eprintln!("init: cannot read /etc/saeos/ttys ({error})");
                String::new()
            }
        }
    };
    let ssh = fs::read_to_string("/proc/cmdline")
        .is_ok_and(|line| {
            line.split_ascii_whitespace()
                .any(|word| word == "saeos.sshd=on")
        })
        .then_some(SshService {
            child: None,
            next_launch: 0,
        });
    supervise(&mut load_services(&config, &available), ssh)
}
