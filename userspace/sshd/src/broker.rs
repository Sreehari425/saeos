//! Privileged listener, host-key and authentication broker, and shell owner.
use crate::crypto;
use crate::exchange::Exchange;
use crate::ipc::{self, Receive, Send};
use crate::policy::{self, Approved, Method, Policy};
use crate::privilege::Privilege;
use crate::stream::{self, Bytes, Fd};
use crate::terminal::Settings;
use crate::transport::Entropy;
use crate::wire::{self, Reader};
use alloc::vec::Vec;
use core::net::Ipv4Addr;
use libsaeos::descriptor::{self, O_CLOEXEC, O_NONBLOCK, POLLIN, POLLOUT, PollFd};
use libsaeos::io::File;
use libsaeos::net::TcpListener;
use libsaeos::prelude::*;
use libsaeos::process::{self, ExitStatus, Fork};
use libsaeos::{raw, session, time, tty};

const MAX_CONNECTIONS: usize = 4;
const AUTH_TIME: u64 = 30 * time::NANOS_PER_SECOND;
const CHANNEL_TIME: u64 = 15 * time::NANOS_PER_SECOND;
const CLEANUP_TIME: u64 = 2 * time::NANOS_PER_SECOND;
const NO_DEADLINE: u64 = u64::MAX;

struct Broker {
    policy: Policy,
    host: crypto::SigningKey,
    entropy: Entropy,
    next_password: u64,
}

#[derive(Default)]
enum Pending {
    #[default]
    None,
    Password(Bytes),
    ShellStart(Fd),
    ShellStatus,
}

struct Connection {
    peer: Ipv4Addr,
    worker: Option<u64>,
    shell: Option<u64>,
    exit: Option<ExitStatus>,
    slave: Option<File>,
    from_worker: Fd,
    to_worker: Fd,
    incoming: Receive,
    outgoing: Option<Send>,
    pending: Pending,
    exchange: Exchange,
    approved: Option<Approved>,
    privilege: Privilege,
    deadline: u64,
    cleanup: Option<u64>,
}

fn checked<T>(value: Option<T>) -> Result<T> {
    value.ok_or(Errno::EINVAL)
}

fn endpoints() -> Result<[Fd; 2]> {
    Ok(descriptor::pipe(O_CLOEXEC | O_NONBLOCK)?.map(Fd))
}

impl Connection {
    fn new(socket: u32, peer: Ipv4Addr, policy: &Policy) -> Result<Self> {
        let master = Fd(tty::open_pty_master_with(O_CLOEXEC | O_NONBLOCK)?);
        let pts = tty::pty_number(master.0)?;
        tty::unlock_pty_slave(master.0)?;
        let slave = File::open_read_write(&format!("/dev/pts/{pts}"))?;
        descriptor::set_close_on_exec(slave.fd(), true)?;
        let [from_worker, send] = endpoints()?;
        let [receive, to_worker] = endpoints()?;
        let arguments = [
            format!("{}", policy.worker_uid),
            format!("{}", policy.worker_gid),
            format!("{socket}"),
            format!("{}", master.0),
            format!("{}", send.0),
            format!("{}", receive.0),
        ];
        let worker = match process::fork()? {
            Fork::Child => {
                // Leave only four descriptors across the exec boundary. The
                // new image sees none of the broker's address space or stdio.
                if raw::close_range(0, 2) < 0 {
                    raw::exit_now(126);
                }
                for fd in [socket, master.0, send.0, receive.0] {
                    if descriptor::set_close_on_exec(fd, false).is_err() {
                        raw::exit_now(126);
                    }
                }
                let [uid, gid, socket, master, request, reply] =
                    arguments.each_ref().map(String::as_str);
                let methods = core::str::from_utf8(policy.methods()).unwrap();
                let _ = process::exec(
                    "/bin/sshd",
                    &[
                        "sshd", "--worker", uid, gid, socket, master, request, reply, methods,
                    ],
                    &[],
                );
                raw::exit_now(126);
            }
            Fork::Parent(pid) => pid,
        };
        drop((master, send, receive));
        Ok(Self {
            peer,
            worker: Some(worker),
            shell: None,
            exit: None,
            slave: Some(slave),
            from_worker,
            to_worker,
            incoming: Receive::default(),
            outgoing: None,
            pending: Pending::None,
            exchange: Exchange::default(),
            approved: None,
            privilege: Privilege::default(),
            deadline: time::now() + AUTH_TIME,
            cleanup: None,
        })
    }

    fn start_shell(&mut self, bytes: &[u8]) -> Result<()> {
        if !self.privilege.start_shell(self.exchange.ready()) {
            return Err(Errno::EPERM);
        }
        let settings = checked(Settings::parse(bytes))?;
        let user = self.approved.take().ok_or(Errno::EPERM)?;
        let slave = self.slave.take().ok_or(Errno::EINVAL)?;
        settings.apply(slave.fd())?;
        let [status_read, status_write] = endpoints()?;
        let pid = match process::fork()? {
            Fork::Child => {
                let error = session::exec_shell_with_status(
                    &user.account,
                    &user.groups,
                    slave.fd(),
                    settings.term,
                    status_write.0,
                );
                // Writing one byte is atomic, and this pipe was empty at fork.
                let _ = stream::write(status_write.0, &[1]);
                let _ = error;
                raw::exit_now(126);
            }
            Fork::Parent(pid) => pid,
        };
        drop((status_write, slave));
        self.shell = Some(pid);
        self.pending = Pending::ShellStart(status_read);
        Ok(())
    }

    fn reply(&mut self, payload: Bytes) {
        self.outgoing = Some(Send::new(payload));
    }

    fn auth_gate(&mut self) -> Result<()> {
        self.privilege
            .authentication_request(self.exchange.ready())
            .then_some(())
            .ok_or(Errno::EPERM)
    }

    fn auth_result(&mut self, user: Option<Approved>) -> Bytes {
        let code = self.privilege.authentication_result(user.is_some());
        if let Some(approved) = user {
            diagnostic!(
                "sshd: accepted {} from {}",
                approved.account.name,
                self.peer
            );
            self.approved = Some(approved);
            self.deadline = time::now() + CHANNEL_TIME;
        }
        Bytes(alloc::vec![code])
    }

    fn request(&mut self, broker: &mut Broker, message: Bytes) -> Result<()> {
        let bytes = &message.0[4..]; // Receive checked and retained the framing header.
        let mut reader = Reader::new(bytes);
        let kind = checked(reader.byte())?;
        let reply = match kind {
            ipc::KEX_BEGIN => {
                let ident = checked(reader.string(253))?;
                checked(reader.end())?;
                self.exchange.begin(ident, &mut broker.entropy)?
            }
            ipc::KEX_FINISH => {
                let proposal = checked(reader.string(8192))?;
                let point = checked(reader.array())?;
                checked(reader.end())?;
                self.exchange
                    .finish(proposal, point, &broker.host, &mut broker.entropy)?
            }
            ipc::AUTH_KEY => {
                self.auth_gate()?;
                let user = checked(reader.string(policy::MAX_USER))?;
                let key_blob = checked(reader.string(128))?;
                let key = checked(wire::public_key(key_blob))?;
                let signed = checked(reader.boolean())?;
                let signature = if signed {
                    Some(checked(reader.array::<64>())?)
                } else {
                    None
                };
                checked(reader.end())?;
                let approved = broker
                    .policy
                    .lookup(user, Method::PublicKey)
                    .filter(|account| policy::authorized(account, key));
                if let Some(signature) = signature {
                    let session = self.exchange.session().ok_or(Errno::EPERM)?;
                    let signed_message = wire::signed_user_request(session, user, key_blob);
                    let verified = crypto::verify(key, &signed_message, signature);
                    self.auth_result(approved.filter(|_| verified))
                } else {
                    let code = self.privilege.key_probe(approved.is_some());
                    Bytes(alloc::vec![code])
                }
            }
            ipc::AUTH_PASSWORD => {
                self.auth_gate()?;
                checked(reader.string(policy::MAX_USER))?;
                checked(reader.string(policy::MAX_PASSWORD))?;
                checked(reader.end())?;
                self.pending = Pending::Password(message);
                return Ok(());
            }
            ipc::START_SHELL => {
                self.start_shell(reader.rest())?;
                return Ok(());
            }
            ipc::SHELL_STATUS => {
                checked(reader.end())?;
                if !self.privilege.started_shell() {
                    return Err(Errno::EPERM);
                }
                self.pending = Pending::ShellStatus;
                self.deadline = self.deadline.min(time::now() + CLEANUP_TIME);
                return Ok(());
            }

            _ => return Err(Errno::EINVAL),
        };
        self.reply(reply);
        Ok(())
    }

    fn tick(&mut self, broker: &mut Broker, now: u64) -> Result<()> {
        if self.worker.is_none() || now >= self.deadline {
            return Err(Errno::ETIMEDOUT);
        }
        match &self.pending {
            Pending::Password(_) if now >= broker.next_password => {
                let Pending::Password(secret) = core::mem::take(&mut self.pending) else {
                    unreachable!()
                };
                let mut reader = Reader::new(&secret.0[5..]);
                let user = checked(reader.string(policy::MAX_USER))?;
                let candidate = checked(reader.string(policy::MAX_PASSWORD))?;
                let approved = broker.policy.lookup(user, Method::Password);
                broker.next_password = now + time::NANOS_PER_SECOND;
                let verified = policy::password(approved.as_ref(), candidate);
                let reply = self.auth_result(approved.filter(|_| verified));
                self.reply(reply);
            }
            Pending::ShellStart(status) => {
                let started = match stream::read(status.0, &mut [0]) {
                    Ok(count) => Some(count == 0),
                    Err(Errno::EAGAIN | Errno::EINTR) => None,
                    Err(error) => return Err(error),
                };
                if let Some(started) = started {
                    if !started {
                        diagnostic!("sshd: shell startup failed for {}", self.peer);
                    }
                    self.pending = Pending::None;
                    self.deadline = if started {
                        NO_DEADLINE
                    } else {
                        now + CLEANUP_TIME
                    };
                    self.reply(Bytes(alloc::vec![u8::from(started)]));
                }
            }
            Pending::ShellStatus => {
                if let Some(status) = self.exit {
                    self.pending = Pending::None;
                    self.reply(Bytes(status.0.to_be_bytes().to_vec()));
                }
            }
            _ => {}
        }
        if let Some(outgoing) = &mut self.outgoing {
            if outgoing.flush(self.to_worker.0)? {
                self.outgoing = None;
            }
        } else if matches!(self.pending, Pending::None)
            && let Some(request) = self.incoming.receive(self.from_worker.0)?
        {
            self.request(broker, request)?;
        }
        Ok(())
    }

    fn pollfds(&self, entries: &mut Vec<PollFd>) {
        if self.cleanup.is_some() {
            return;
        }
        match self.pending {
            Pending::None => {
                if self.outgoing.is_some() {
                    entries.push(PollFd::new(self.to_worker.0 as i32, POLLOUT));
                } else {
                    entries.push(PollFd::new(self.from_worker.0 as i32, POLLIN));
                }
            }
            Pending::ShellStart(ref fd) => entries.push(PollFd::new(fd.0 as i32, POLLIN)),
            _ => {}
        }
    }

    fn abort(&mut self, now: u64) {
        let until = *self.cleanup.get_or_insert_with(|| {
            self.slave = None;
            self.pending = Pending::None;
            self.outgoing = None;
            // Dropping the worker's final master sends hangup to the shell.
            if let Some(worker) = self.worker {
                let _ = process::terminate_child(worker);
            }
            now + CLEANUP_TIME
        });
        if now >= until
            && let Some(shell) = self.shell
        {
            let _ = process::terminate_child(shell);
        }
    }

    fn done(&self) -> bool {
        self.worker.is_none() && self.shell.is_none()
    }
}

pub fn serve() -> Result<()> {
    if process::uid() != 0 {
        return Err(Errno::EPERM);
    }
    let mut entropy = Entropy::open()?;
    entropy.fill(&mut [0; 1], time::now() + 5 * time::NANOS_PER_SECOND)?;
    let policy =
        Policy::load().inspect_err(|error| diagnostic!("sshd: service configuration ({error})"))?;
    let host = policy::host_key().inspect_err(|error| diagnostic!("sshd: host key ({error})"))?;
    let mut broker = Broker {
        policy,
        host,
        entropy,
        next_password: 0,
    };
    let listener = TcpListener::bind(broker.policy.bind, MAX_CONNECTIONS as u32)?;
    diagnostic!("sshd: listening on {}", broker.policy.bind);
    let mut connections: Vec<Connection> = Vec::new();
    loop {
        while let Ok(Some((pid, status))) = process::try_wait(None) {
            for connection in &mut connections {
                if connection.worker == Some(pid) {
                    connection.worker = None;
                }
                if connection.shell == Some(pid) {
                    connection.shell = None;
                    connection.exit = Some(status);
                    connection.deadline = connection.deadline.min(time::now() + CHANNEL_TIME);
                }
            }
        }
        let now = time::now();
        for connection in &mut connections {
            if connection.cleanup.is_some() {
                connection.abort(now);
            } else if let Err(error) = connection.tick(&mut broker, now) {
                if error != Errno::EPIPE && connection.worker.is_some() {
                    diagnostic!("sshd: closing {} ({error})", connection.peer);
                }
                connection.abort(now);
            }
        }
        connections.retain(|connection| !connection.done());

        // One accept per turn keeps an incoming connection flood from
        // starving already authenticated sessions or their cleanup.
        match listener.accept() {
            Ok((socket, peer)) => {
                if connections.len() < MAX_CONNECTIONS && broker.policy.accepts(*peer.ip()) {
                    match Connection::new(socket.fd(), *peer.ip(), &broker.policy) {
                        Ok(connection) => connections.push(connection),
                        Err(error) => diagnostic!("sshd: cannot start worker ({error})"),
                    }
                }
            }
            Err(Errno::EAGAIN | Errno::EINTR) => {}
            Err(error) => return Err(error),
        }
        let mut pollfds = alloc::vec![PollFd::new(listener.fd() as i32, POLLIN)];
        for connection in &connections {
            connection.pollfds(&mut pollfds);
        }
        // wait4(WNOHANG) is checked between polls, including a shell with
        // closed stdio and a worker still draining the encrypted stream.
        match descriptor::poll(&mut pollfds, if connections.is_empty() { -1 } else { 25 }) {
            Ok(_) | Err(Errno::EINTR) => {}
            Err(error) => return Err(error),
        }
    }
}
