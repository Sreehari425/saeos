//! Localhost-only test fixture for multiplexing a TCP stream and a fixed PTY peer.

use super::{say, spawn, terminal_io, wait_for};
use alloc::{boxed::Box, format, vec};
use libsaeos::descriptor::{
    self, O_CLOEXEC, O_NONBLOCK, POLLERR, POLLHUP, POLLIN, POLLOUT, PollFd,
};
use libsaeos::net::{TcpListener, TcpStream};
use libsaeos::{Errno, close, killed_by, open, process, raw, read, tty, write};

const SIZE: usize = 128 * 1024;
const BUFFER: usize = 32 * 1024;
const FAILURE: i32 = 173;
const TIMEOUT_MS: i32 = 6000;

pub(super) fn run(listener: &TcpListener) {
    assert!(descriptor::close_on_exec(listener.fd()).unwrap());
    let mut entries = [PollFd::new(listener.fd() as i32, POLLIN)];
    assert_eq!(descriptor::poll(&mut entries, 0), Ok(0));
    say(b"usertest: tcp PTY listening\n");
    assert_eq!(descriptor::poll(&mut entries, TIMEOUT_MS), Ok(1));
    assert_eq!(entries[0].revents, POLLIN);
    let (stream, _) = listener.accept().expect("accept PTY relay client");
    assert!(descriptor::close_on_exec(stream.fd()).unwrap());
    let (master, slave, number) = terminal_io::pair(O_NONBLOCK | O_CLOEXEC);
    tty::Termios::get(slave).unwrap().raw().set(slave).unwrap();
    descriptor::set_nonblocking(slave, true).unwrap();

    let child = spawn(|| {
        close(listener.fd());
        close(stream.fd());
        close(master);
        process::setsid().unwrap();
        tty::attach_controlling(slave).unwrap();
        peer(slave)
    });
    assert_eq!(close(slave), 0);

    relay(&stream, master);
    assert_eq!(close(master), 0);
    assert_eq!(killed_by(wait_for(child, FAILURE)), Some(1));
    assert_eq!(
        open(format!("/dev/pts/{number}\0").as_bytes(), raw::O_RDWR),
        -i64::from(Errno::ENOENT.0),
    );
    say(b"usertest: tcp PTY relay PASS\n");
}

fn peer(slave: u32) -> ! {
    let mut input = vec![0; BUFFER].into_boxed_slice();
    let output = vec![b'y'; BUFFER].into_boxed_slice();
    let (mut received, mut sent) = (0, 0);
    let mut short_write = false;
    while received < SIZE || sent < SIZE {
        let mut events = 0;
        if received < SIZE {
            events |= POLLIN;
        }
        if sent < SIZE {
            events |= POLLOUT;
        }
        let mut entries = [PollFd::new(slave as i32, events)];
        assert_eq!(descriptor::poll(&mut entries, TIMEOUT_MS), Ok(1));
        let ready = entries[0].revents;
        assert_eq!(ready & (POLLERR | POLLHUP), 0);
        if ready & POLLIN != 0
            && let Some(count) = transfer(read(slave, &mut input))
        {
            assert!(count != 0 && input[..count].iter().all(|&value| value == b'x'));
            received += count;
            assert!(received <= SIZE);
        }
        if ready & POLLOUT != 0 {
            let size = (SIZE - sent).min(output.len());
            if let Some(count) = transfer(write(slave, &output[..size])) {
                short_write |= count < size;
                sent += count;
            }
        }
    }
    assert!(short_write);
    let mut entries = [PollFd::new(slave as i32, POLLOUT)];
    for index in 0..4 {
        assert_eq!(descriptor::poll(&mut entries, TIMEOUT_MS), Ok(1));
        assert_eq!(write(slave, &b"done"[index..=index]), 1);
    }
    // The parent's final master close must terminate the attached process.
    panic!(
        "PTY hangup did not terminate peer: {:?}",
        descriptor::poll(&mut [], -1)
    );
}

fn transfer(result: i64) -> Option<usize> {
    if result == -i64::from(Errno::EAGAIN.0) {
        return None;
    }
    assert!(result >= 0, "relay I/O returned {result}");
    Some(result as usize)
}

struct Pending {
    bytes: Box<[u8]>,
    start: usize,
    end: usize,
}

impl Pending {
    fn new() -> Self {
        Self {
            bytes: vec![0; BUFFER].into_boxed_slice(),
            start: 0,
            end: 0,
        }
    }

    fn empty(&self) -> bool {
        self.start == self.end
    }

    fn fill(&mut self, read: impl FnOnce(&mut [u8]) -> Option<usize>) -> Option<usize> {
        let count = read(&mut self.bytes)?;
        self.start = 0;
        self.end = count;
        Some(count)
    }

    fn drain(&mut self, write: impl FnOnce(&[u8]) -> Option<usize>) {
        if let Some(count) = write(&self.bytes[self.start..self.end]) {
            self.start += count;
        }
    }
}

fn relay(stream: &TcpStream, master: u32) {
    let mut incoming = Pending::new();
    let mut outgoing = Pending::new();
    loop {
        let mut events = [
            PollFd::new(
                stream.fd() as i32,
                interests(incoming.empty(), !outgoing.empty()),
            ),
            PollFd::new(
                master as i32,
                interests(outgoing.empty(), !incoming.empty()),
            ),
        ];
        assert!(
            descriptor::poll(&mut events, TIMEOUT_MS).unwrap() > 0,
            "relay stalled"
        );
        let socket = events[0].revents;
        let terminal = events[1].revents;
        assert_eq!(terminal & (POLLERR | POLLHUP), 0, "PTY peer exited early");

        if socket & POLLOUT != 0 {
            outgoing.drain(|bytes| match stream.write(bytes) {
                Ok(count) => Some(count),
                Err(Errno::EAGAIN) => None,
                Err(error) => panic!("socket relay write: {error}"),
            });
        }
        if terminal & POLLOUT != 0 {
            incoming.drain(|bytes| transfer(write(master, bytes)));
        }
        if socket & (POLLIN | POLLHUP | POLLERR) != 0 && incoming.empty() {
            let count = incoming.fill(|bytes| match stream.read(bytes) {
                Ok(count) => Some(count),
                Err(Errno::EAGAIN) => None,
                Err(Errno::ECONNRESET) => Some(0),
                Err(error) => panic!("socket relay read: {error}"),
            });
            if count == Some(0) {
                assert!(outgoing.empty(), "client closed before the output drained");
                return;
            }
        }
        if terminal & POLLIN != 0 && outgoing.empty() {
            outgoing.fill(|bytes| transfer(read(master, bytes)));
        }
    }
}

fn interests(readable: bool, writable: bool) -> i16 {
    (i16::from(readable) * POLLIN) | (i16::from(writable) * POLLOUT)
}
