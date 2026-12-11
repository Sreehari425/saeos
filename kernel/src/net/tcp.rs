//! Bounded, nonblocking IPv4 TCP. All connection state belongs to the network
//! stack; stream inodes are handles and the worker notices when the last closes.

use super::tcp_wire::{ACK, Endpoints, FIN, MSS, RST, SYN, Segment};
use crate::fs::errno::{Errno, FsResult};
use crate::fs::inode::{Inode, InodeKind, Stat};
use crate::fs::readiness::*;
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
use core::net::{Ipv4Addr, SocketAddrV4};

const MAX_CONNECTIONS: usize = 64;
const MAX_HANDLES: usize = 64;
const MAX_BACKLOG: usize = 8;
const BUFFER: usize = 16 * 1024;
const HANDSHAKE_MS: u64 = 15_000;
const ACCEPT_MS: u64 = 30_000;
const CLOSE_MS: u64 = 60_000;
const TIME_WAIT_MS: u64 = 60_000;
const MAX_RTO: u64 = 60_000;
const MIN_RTO: u64 = 1_000;
const NO_PROGRESS_MS: u64 = 120_000;
const FIRST_EPHEMERAL: u16 = 49152;

fn before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

pub struct Socket(u64, core::sync::atomic::AtomicBool);

impl Inode for Socket {
    fn stat(&self) -> Stat {
        Stat {
            ino: self.0,
            fs_id: 0,
            kind: InodeKind::Socket,
            size: 0,
            nlink: 1,
            mtime_ns: 0,
            permissions: crate::fs::credentials::Permissions::root(0o666),
        }
    }

    fn supports_nonblocking(&self) -> bool {
        true
    }

    fn seekable(&self) -> bool {
        false
    }

    #[cfg(not(host_model))]
    fn write_at(&self, _offset: u64, bytes: &[u8]) -> FsResult<usize> {
        super::tcp_write(self, bytes)
    }

    #[cfg(not(host_model))]
    fn poll_events(&self) -> i16 {
        super::with_tcp(|tcp, _, _| Ok(tcp.readiness(self))).unwrap_or(POLLERR | POLLHUP)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Handle {
    socket: Weak<Socket>,
    id: u64,
    address: SocketAddrV4,
    backlog: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    SynSent,
    SynReceived,
    Open,
    TimeWait,
    Dead(Errno),
}

struct Timer {
    started: u64,
    due: u64,
    sample: Option<(u32, u64)>,
}

struct Connection {
    endpoints: Endpoints,
    owner: Option<(u64, Weak<Socket>)>,
    listener: Option<u64>,
    phase: Phase,
    established: bool,
    una: u32,
    next: u32,
    receive_next: u32,
    send_window: usize,
    window_seq: u32,
    window_ack: u32,
    mss: usize,
    send: VecDeque<u8>,
    receive: VecDeque<u8>,
    ack: bool,
    write_closed: bool,
    fin_sent: bool,
    fin_acked: bool,
    peer_fin: bool,
    error_reported: bool,
    active_close: bool,
    deadline: Option<u64>,
    timer: Option<Timer>,
    rto: u64,
    srtt: u64,
    variation: u64,
    cwnd: usize,
    threshold: usize,
}

impl Connection {
    fn new(endpoints: Endpoints, isn: u32, now: u64) -> Self {
        Self {
            endpoints,
            owner: None,
            listener: None,
            phase: Phase::SynSent,
            established: false,
            una: isn,
            next: isn,
            receive_next: 0,
            send_window: 0,
            window_seq: 0,
            window_ack: 0,
            mss: MSS,
            send: VecDeque::new(),
            receive: VecDeque::new(),
            ack: false,
            write_closed: false,
            fin_sent: false,
            fin_acked: false,
            peer_fin: false,
            error_reported: false,
            active_close: false,
            deadline: Some(now.saturating_add(HANDSHAKE_MS)),
            timer: None,
            rto: MIN_RTO,
            srtt: 0,
            variation: 0,
            cwnd: MSS,
            threshold: u16::MAX as usize,
        }
    }

    fn set_peer_syn(&mut self, segment: &Segment<'_>) {
        self.receive_next = segment.seq.wrapping_add(1);
        self.window_seq = segment.seq;
        self.window_ack = segment.ack;
        self.send_window = usize::from(segment.window);
        self.mss = usize::from(segment.mss.unwrap_or(536)).min(MSS);
        self.cwnd = self.mss;
    }

    fn establish(&mut self, now: u64, ack: u32) {
        self.update_timer(now, ack);
        self.una = ack;
        self.phase = Phase::Open;
        self.established = true;
        self.deadline = self.listener.map(|_| now.saturating_add(ACCEPT_MS));
    }

    fn fail(&mut self, error: Errno) {
        self.phase = Phase::Dead(error);
        self.send = VecDeque::new();
        self.timer = None;
    }

    fn attach(&mut self, socket: &Arc<Socket>) {
        self.owner = Some((socket.0, Arc::downgrade(socket)));
        self.listener = None;
        if self.phase == Phase::Open {
            self.deadline = None;
        }
    }

    fn flight(&self) -> usize {
        self.next.wrapping_sub(self.una) as usize
    }

    fn advertised_window(&self) -> u16 {
        (BUFFER - self.receive.len()) as u16
    }

    fn transmit(
        &self,
        seq: u32,
        flags: u8,
        data: &[u8],
        emit: &mut impl FnMut(Endpoints, &Segment<'_>) -> bool,
    ) -> bool {
        emit(
            self.endpoints,
            &Segment {
                seq,
                ack: self.receive_next,
                flags,
                window: self.advertised_window(),
                mss: (flags & SYN != 0).then_some(MSS as u16),
                data,
            },
        )
    }

    fn start_timer(&mut self, now: u64) {
        if self.timer.is_none() {
            self.timer = Some(Timer {
                started: now,
                due: now.saturating_add(self.rto),
                sample: Some((self.next, now)),
            });
        }
    }

    fn update_timer(&mut self, now: u64, ack: u32) {
        if let Some(timer) = self.timer.as_mut() {
            if let Some((end, sent)) = timer.sample
                && !before(ack, end)
            {
                let sample = now.saturating_sub(sent).max(1);
                if self.srtt == 0 {
                    self.srtt = sample;
                    self.variation = sample / 2;
                } else {
                    self.variation = (3 * self.variation + self.srtt.abs_diff(sample)) / 4;
                    self.srtt = (7 * self.srtt + sample) / 8;
                }
                self.rto = (self.srtt + (4 * self.variation).max(10)).clamp(MIN_RTO, MAX_RTO);
                timer.sample = None;
            }
            timer.due = now.saturating_add(self.rto);
            timer.started = now;
        }
        if ack == self.next {
            self.timer = None;
        }
    }

    fn acknowledge(&mut self, now: u64, ack: u32) {
        if self.una == ack {
            return;
        }
        let count = ack.wrapping_sub(self.una) as usize;
        let data = count.min(self.send.len());
        self.send.drain(..data);
        self.una = ack;
        self.fin_acked |= self.fin_sent && ack == self.next;
        self.update_timer(now, ack);
        if data != 0 {
            let increase = if self.cwnd < self.threshold {
                data.min(self.mss)
            } else {
                (self.mss * data / self.cwnd).max(1)
            };
            self.cwnd = (self.cwnd + increase).min(u16::MAX as usize);
        }
    }

    fn input(&mut self, segment: &Segment<'_>, now: u64) {
        match self.phase {
            Phase::Dead(_) => return,
            Phase::TimeWait => {
                if segment.has(FIN) && segment.seq.wrapping_add(segment.len()) == self.receive_next
                {
                    self.deadline = Some(now.saturating_add(TIME_WAIT_MS));
                    self.ack = true;
                }
                return;
            }
            Phase::SynSent => {
                let valid_ack =
                    self.next != self.una && segment.has(ACK) && segment.ack == self.next;
                if segment.has(RST) {
                    if valid_ack {
                        self.fail(Errno::ECONNREFUSED);
                    }
                } else if segment.has(SYN) && (!segment.has(ACK) || valid_ack) {
                    self.set_peer_syn(segment);
                    if valid_ack {
                        self.establish(now, segment.ack);
                        self.ack = true;
                    } else {
                        self.phase = Phase::SynReceived;
                        self.timer = None;
                        self.next = self.una;
                    }
                }
                return;
            }
            Phase::SynReceived => {
                if segment.has(RST) {
                    if segment.seq == self.receive_next {
                        self.fail(Errno::ECONNRESET);
                    }
                    return;
                }
                if segment.has(SYN)
                    && !segment.has(ACK)
                    && segment.seq.wrapping_add(1) == self.receive_next
                {
                    if let Some(timer) = self.timer.as_mut() {
                        timer.due = now;
                    }
                    return;
                }
                let seq = segment.seq.wrapping_add(u32::from(segment.has(SYN)));
                if !segment.has(ACK)
                    || segment.ack != self.next
                    || self.next == self.una
                    || seq != self.receive_next
                {
                    return;
                }
                self.establish(now, segment.ack);
                if segment.has(SYN) {
                    self.ack = true;
                    return;
                }
            }
            Phase::Open => {}
        }

        if segment.has(RST) {
            if segment.seq == self.receive_next {
                self.fail(Errno::ECONNRESET);
            } else if segment.seq.wrapping_sub(self.receive_next)
                < u32::from(self.advertised_window())
            {
                self.ack = true;
            }
            return;
        }
        if segment.has(SYN) || !segment.has(ACK) {
            self.ack = true;
            return;
        }
        // A segment can overlap the left edge (retransmitted bytes), but its
        // first new byte must be in the advertised window. No out-of-order queue.
        let overlap = if before(segment.seq, self.receive_next) {
            self.receive_next.wrapping_sub(segment.seq)
        } else {
            0
        };
        let ahead = segment.seq.wrapping_sub(self.receive_next);
        let window = u32::from(self.advertised_window());
        let acceptable = if overlap != 0 {
            window != 0 && overlap < segment.len()
        } else if window == 0 {
            ahead == 0 && segment.len() == 0
        } else {
            ahead < window
        };
        if !acceptable || before(self.next, segment.ack) {
            self.ack = true;
            return;
        }

        if !before(segment.ack, self.una) {
            if before(self.window_seq, segment.seq)
                || (self.window_seq == segment.seq && !before(segment.ack, self.window_ack))
            {
                self.send_window = usize::from(segment.window);
                self.window_seq = segment.seq;
                self.window_ack = segment.ack;
            }
            self.acknowledge(now, segment.ack);
        }

        if segment.len() != 0 {
            self.ack = true;
        }
        if self.peer_fin || ahead != 0 && overlap == 0 {
            return;
        }
        let skip = overlap as usize;
        let data = segment.data.get(skip..).unwrap_or_default();
        let available = BUFFER - self.receive.len();
        let take = data.len().min(available);
        if self.owner.is_some() || self.listener.is_some() {
            self.receive.extend(&data[..take]);
        }
        self.receive_next = self.receive_next.wrapping_add(take as u32);
        if segment.has(FIN) && take == data.len() && take < available {
            self.peer_fin = true;
            self.receive_next = self.receive_next.wrapping_add(1);
        }
    }

    fn poll(&mut self, now: u64, emit: &mut impl FnMut(Endpoints, &Segment<'_>) -> bool) {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            if self.phase == Phase::Open {
                self.transmit(self.next, RST | ACK, &[], emit);
            }
            if self.phase == Phase::TimeWait {
                self.phase = Phase::Dead(Errno::ENOTCONN);
            } else if !matches!(self.phase, Phase::Dead(_)) {
                self.fail(Errno::ETIMEDOUT);
            }
            return;
        }
        if matches!(self.phase, Phase::Dead(_)) {
            return;
        }
        if self
            .timer
            .as_ref()
            .is_some_and(|timer| now.saturating_sub(timer.started) >= NO_PROGRESS_MS)
        {
            self.fail(Errno::ETIMEDOUT);
            return;
        }
        let resend = self.timer.as_ref().is_some_and(|timer| now >= timer.due);
        if matches!(self.phase, Phase::SynSent | Phase::SynReceived) {
            let flags = SYN
                | if self.phase == Phase::SynReceived {
                    ACK
                } else {
                    0
                };
            if (self.next == self.una || resend) && self.transmit(self.una, flags, &[], emit) {
                self.next = self.una.wrapping_add(1);
                if resend {
                    self.backoff(now);
                } else {
                    self.start_timer(now);
                }
            }
            return;
        }

        if self.phase == Phase::Open {
            self.poll_send(now, resend, emit);
        }
        if self.ack && self.transmit(self.next, ACK, &[], emit) {
            self.ack = false;
        }
        if self.phase == Phase::Open && self.peer_fin && self.fin_acked && !self.ack {
            if self.active_close {
                self.phase = Phase::TimeWait;
                self.deadline = Some(now.saturating_add(TIME_WAIT_MS));
            } else {
                self.phase = Phase::Dead(Errno::ENOTCONN);
            }
        }
    }

    fn backoff(&mut self, now: u64) {
        self.rto = (self.rto * 2).min(MAX_RTO);
        let timer = self.timer.as_mut().expect("retransmit timer");
        timer.due = now.saturating_add(self.rto);
        timer.sample = None;
    }

    fn poll_send(
        &mut self,
        now: u64,
        resend: bool,
        emit: &mut impl FnMut(Endpoints, &Segment<'_>) -> bool,
    ) {
        let flight = self.flight();
        let mut bytes = [0; MSS];
        if resend && flight != 0 {
            let len = flight
                .min(self.send.len())
                .min(self.mss)
                .min(self.send_window.max(1));
            for (dst, src) in bytes.iter_mut().zip(&self.send).take(len) {
                *dst = *src;
            }
            let flags = ACK | if len == 0 && self.fin_sent { FIN } else { 0 };
            if self.transmit(self.una, flags, &bytes[..len], emit) {
                self.ack = false;
                if self.send_window != 0 {
                    self.threshold = (flight / 2).max(2 * self.mss);
                    self.cwnd = self.mss;
                }
                self.backoff(now);
            }
            return;
        }

        let credit = self.send_window.min(self.cwnd).saturating_sub(flight);
        let len = self
            .send
            .len()
            .saturating_sub(flight)
            .min(credit)
            .min(self.mss);
        if len > 0 {
            for (dst, src) in bytes
                .iter_mut()
                .zip(self.send.iter().skip(flight))
                .take(len)
            {
                *dst = *src;
            }
            if self.transmit(self.next, ACK, &bytes[..len], emit) {
                self.ack = false;
                self.next = self.next.wrapping_add(len as u32);
                if self.timer.is_none() || flight == 0 {
                    self.timer = None;
                    self.start_timer(now);
                }
            }
        } else if self.write_closed
            && !self.fin_sent
            && flight == 0
            && self.send.is_empty()
            && credit != 0
        {
            if self.transmit(self.next, ACK | FIN, &[], emit) {
                self.ack = false;
                self.fin_sent = true;
                self.active_close = !self.peer_fin;
                self.next = self.next.wrapping_add(1);
                self.timer = None;
                self.start_timer(now);
            }
        } else if self.send_window == 0
            && flight == 0
            && (!self.send.is_empty() || self.write_closed && !self.fin_sent)
        {
            if self.timer.is_none() {
                self.start_timer(now);
            } else if resend {
                if let Some(byte) = self.send.front() {
                    // A byte probe can be accepted if the peer has reopened
                    // its window since the last update.
                    if self.transmit(self.next, ACK, core::slice::from_ref(byte), emit) {
                        self.next = self.next.wrapping_add(1);
                        self.ack = false;
                        self.backoff(now);
                    }
                } else if self.transmit(self.next.wrapping_sub(1), ACK, &[], emit) {
                    self.ack = false;
                    self.backoff(now);
                }
            }
        } else if flight == 0 {
            self.timer = None;
        }
    }

    fn readiness(&self) -> i16 {
        let mut events = 0;
        if !self.receive.is_empty() || self.peer_fin {
            events |= POLLIN;
        }
        if self.peer_fin {
            events |= POLLRDHUP;
        }
        if self.peer_fin && self.write_closed {
            events |= POLLHUP;
        }
        match self.phase {
            Phase::Open if !self.write_closed && self.send.len() < BUFFER => events | POLLOUT,
            Phase::Dead(Errno::ENOTCONN) if self.peer_fin => events | POLLHUP,
            Phase::Dead(_) => events | POLLERR | POLLHUP,
            Phase::TimeWait => events | POLLHUP,
            _ => events,
        }
    }

    fn read<T>(&mut self, limit: usize, copy: impl FnOnce(&[u8]) -> FsResult<T>) -> FsResult<T> {
        if limit == 0 {
            return copy(&[]);
        }
        if self.receive.is_empty() {
            if let Phase::Dead(error) = self.phase
                && (error != Errno::ENOTCONN || !self.peer_fin)
            {
                return Err(error);
            }
            return if self.peer_fin {
                copy(&[])
            } else {
                Err(Errno::EAGAIN)
            };
        }
        let count = limit.min(self.receive.len());
        let result = copy(&self.receive.make_contiguous()[..count])?;
        self.receive.drain(..count);
        self.ack = true;
        Ok(result)
    }

    fn write(&mut self, bytes: &[u8]) -> FsResult<usize> {
        if let Phase::Dead(error) = self.phase {
            return Err(if self.write_closed {
                Errno::EPIPE
            } else {
                error
            });
        }
        if self.write_closed {
            return Err(Errno::EPIPE);
        }
        if self.phase != Phase::Open {
            return Err(Errno::EAGAIN);
        }
        let count = bytes.len().min(BUFFER - self.send.len());
        if count == 0 && !bytes.is_empty() {
            return Err(Errno::EAGAIN);
        }
        self.send.extend(&bytes[..count]);
        Ok(count)
    }
}

#[derive(Default)]
pub struct Tcp {
    handles: Vec<Handle>,
    connections: Vec<Connection>,
    next_id: u64,
    readiness_generation: u64,
}

impl Tcp {
    pub fn readiness(&self, socket: &Socket) -> i16 {
        if let Some(connection) = self.connections.iter().find(|connection| {
            connection
                .owner
                .as_ref()
                .is_some_and(|(id, _)| *id == socket.0)
        }) {
            return connection.readiness();
        }
        if let Some(handle) = self.handles.iter().find(|handle| handle.id == socket.0) {
            if handle.backlog == 0 {
                return POLLHUP;
            }
            return if self.connections.iter().any(|connection| {
                connection.listener == Some(socket.0) && connection.phase == Phase::Open
            }) {
                POLLIN
            } else {
                0
            };
        }
        POLLERR | POLLHUP
    }

    #[cfg(not(host_model))]
    pub fn readiness_generation(&self) -> u64 {
        self.readiness_generation
    }

    fn new_handle(&mut self) -> Arc<Socket> {
        self.next_id += 1;
        Arc::new(Socket(
            self.next_id,
            core::sync::atomic::AtomicBool::new(false),
        ))
    }

    pub fn endpoints(&mut self, socket: &Socket) -> FsResult<(SocketAddrV4, Option<SocketAddrV4>)> {
        if let Some(c) = self.connection(socket) {
            return Ok((
                c.endpoints.local,
                c.established.then_some(c.endpoints.remote),
            ));
        }
        Ok((self.handle(socket)?.address, None))
    }
    pub fn socket_error(&mut self, socket: &Socket) -> i32 {
        if let Some(c) = self.connection(socket) {
            if let Phase::Dead(e) = c.phase
                && !(e == Errno::ENOTCONN && c.peer_fin)
            {
                if !c.error_reported {
                    c.error_reported = true;
                    return e as i32;
                }
            }
        }
        0
    }
    pub fn reuseaddr(&self, socket: &Socket, value: Option<bool>) -> bool {
        use core::sync::atomic::Ordering;
        if let Some(value) = value {
            socket.1.store(value, Ordering::Relaxed);
        }
        socket.1.load(Ordering::Relaxed)
    }
    pub fn open(&mut self) -> FsResult<Arc<Socket>> {
        self.handles
            .retain(|handle| handle.socket.strong_count() != 0);
        if self.handles.len() >= MAX_HANDLES {
            return Err(Errno::ENOBUFS);
        }
        let socket = self.new_handle();
        self.handles.push(Handle {
            socket: Arc::downgrade(&socket),
            id: socket.0,
            address: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0),
            backlog: 0,
        });
        Ok(socket)
    }

    fn connection(&mut self, socket: &Socket) -> Option<&mut Connection> {
        self.connections.iter_mut().find(|connection| {
            connection
                .owner
                .as_ref()
                .is_some_and(|(id, _)| *id == socket.0)
        })
    }

    fn handle(&mut self, socket: &Socket) -> FsResult<&mut Handle> {
        self.handles
            .iter_mut()
            .find(|handle| handle.id == socket.0)
            .ok_or(Errno::EINVAL)
    }

    fn port_used(&self, port: u16, exclude: u64) -> bool {
        self.handles.iter().any(|handle| {
            handle.id != exclude
                && handle.address.port() == port
                && handle.socket.strong_count() != 0
        }) || self.connections.iter().any(|connection| {
            connection.endpoints.local.port() == port
                && connection.listener.is_none()
                && !matches!(connection.phase, Phase::Dead(_))
        })
    }

    fn ephemeral(&self, entropy: u16) -> FsResult<u16> {
        // At most one port per bounded handle or connection can be occupied.
        (0..=MAX_HANDLES + MAX_CONNECTIONS)
            .map(|step| FIRST_EPHEMERAL | (entropy.wrapping_add(step as u16) & 0x3fff))
            .find(|port| !self.port_used(*port, 0))
            .ok_or(Errno::EADDRINUSE)
    }

    pub fn bind(
        &mut self,
        socket: &Socket,
        mut address: SocketAddrV4,
        local: Ipv4Addr,
        entropy: impl FnOnce() -> FsResult<u64>,
    ) -> FsResult<()> {
        let handle = self.handle(socket)?;
        if handle.address.port() != 0 {
            return Err(Errno::EINVAL);
        }
        if !address.ip().is_unspecified() && *address.ip() != local {
            return Err(Errno::EADDRNOTAVAIL);
        }
        if address.port() == 0 {
            address.set_port(self.ephemeral(entropy()? as u16)?);
        } else if self.handles.iter().any(|h| {
            h.id != socket.0 && h.address.port() == address.port() && h.socket.strong_count() != 0
        }) || self.connections.iter().any(|c| {
            c.endpoints.local.port() == address.port()
                && c.listener.is_none()
                && !matches!(c.phase, Phase::Dead(_))
                && !(self.reuseaddr(socket, None) && c.phase == Phase::TimeWait)
        }) {
            return Err(Errno::EADDRINUSE);
        }
        self.handle(socket)?.address = address;
        Ok(())
    }

    pub fn listen(&mut self, socket: &Socket, backlog: usize) -> FsResult<()> {
        let handle = self.handle(socket)?;
        if handle.address.port() == 0 {
            return Err(Errno::EINVAL);
        }
        handle.backlog = backlog.clamp(1, MAX_BACKLOG);
        Ok(())
    }

    pub fn connect(
        &mut self,
        socket: &Arc<Socket>,
        remote: SocketAddrV4,
        local: Ipv4Addr,
        now: u64,
        entropy: impl FnOnce() -> FsResult<u64>,
    ) -> FsResult<()> {
        if let Some(connection) = self.connection(socket) {
            return Err(match connection.phase {
                Phase::SynSent | Phase::SynReceived => Errno::EALREADY,
                Phase::Open | Phase::TimeWait => Errno::EISCONN,
                Phase::Dead(error) => error,
            });
        }
        let handle = self.handle(socket)?;
        if handle.backlog != 0 {
            return Err(Errno::EINVAL);
        }
        let mut bound = handle.address;
        if self.connections.len() >= MAX_CONNECTIONS {
            return Err(Errno::ENOBUFS);
        }
        if !bound.ip().is_unspecified() && *bound.ip() != local {
            return Err(Errno::EADDRNOTAVAIL);
        }
        if remote.port() == 0 {
            return Err(Errno::EINVAL);
        }
        let random = entropy()?;
        if bound.port() == 0 {
            bound.set_port(self.ephemeral((random >> 32) as u16)?);
        }
        bound.set_ip(local);
        let endpoints = Endpoints {
            local: bound,
            remote,
        };
        let mut connection = Connection::new(endpoints, random as u32, now);
        connection.attach(socket);
        self.handles.retain(|handle| handle.id != socket.0);
        self.connections.push(connection);
        Err(Errno::EINPROGRESS)
    }

    pub fn accept<T>(
        &mut self,
        socket: &Socket,
        install: impl FnOnce(Arc<Socket>, SocketAddrV4) -> FsResult<T>,
    ) -> FsResult<T> {
        if self.handle(socket)?.backlog == 0 {
            return Err(Errno::EINVAL);
        }
        let index = self
            .connections
            .iter()
            .position(|connection| {
                connection.listener == Some(socket.0) && connection.phase == Phase::Open
            })
            .ok_or(Errno::EAGAIN)?;
        let child = self.new_handle();
        let remote = self.connections[index].endpoints.remote;
        let result = install(child.clone(), remote)?;
        self.connections[index].attach(&child);
        Ok(result)
    }

    pub fn read<T>(
        &mut self,
        socket: &Socket,
        limit: usize,
        copy: impl FnOnce(&[u8]) -> FsResult<T>,
    ) -> FsResult<T> {
        self.connection(socket)
            .ok_or(Errno::ENOTCONN)?
            .read(limit, copy)
    }

    pub fn write(&mut self, socket: &Socket, bytes: &[u8]) -> FsResult<usize> {
        self.connection(socket).ok_or(Errno::ENOTCONN)?.write(bytes)
    }

    pub fn shutdown(&mut self, socket: &Socket) -> FsResult<()> {
        let connection = self.connection(socket).ok_or(Errno::ENOTCONN)?;
        if connection.phase != Phase::Open {
            return Err(Errno::ENOTCONN);
        }
        if !connection.write_closed {
            connection.write_closed = true;
            self.readiness_generation = self.readiness_generation.wrapping_add(1);
        }
        Ok(())
    }

    pub fn input(
        &mut self,
        endpoints: Endpoints,
        segment: &Segment<'_>,
        now: u64,
        entropy: impl FnOnce() -> FsResult<u64>,
        mut emit: impl FnMut(Endpoints, &Segment<'_>) -> bool,
    ) {
        if let Some(connection) = self.connections.iter_mut().find(|connection| {
            connection.endpoints == endpoints && !matches!(connection.phase, Phase::Dead(_))
        }) {
            let before = connection.readiness();
            let was_open = connection.phase == Phase::Open;
            connection.input(segment, now);
            if before != connection.readiness() || was_open != (connection.phase == Phase::Open) {
                self.readiness_generation = self.readiness_generation.wrapping_add(1);
            }
            return;
        }
        if segment.has(RST) {
            return;
        }
        let listener = self.handles.iter().find(|handle| {
            handle.backlog != 0
                && handle.socket.strong_count() != 0
                && handle.address.port() == endpoints.local.port()
                && (handle.address.ip().is_unspecified()
                    || handle.address.ip() == endpoints.local.ip())
        });
        if let Some(listener) = listener
            && segment.has(SYN)
            && !segment.has(ACK)
        {
            if self.connections.len() < MAX_CONNECTIONS
                && self
                    .connections
                    .iter()
                    .filter(|connection| {
                        connection.listener == Some(listener.id)
                            && !matches!(connection.phase, Phase::Dead(_))
                    })
                    .count()
                    < listener.backlog
                && let Ok(random) = entropy()
            {
                let mut connection = Connection::new(endpoints, random as u32, now);
                connection.phase = Phase::SynReceived;
                connection.listener = Some(listener.id);
                connection.set_peer_syn(segment);
                self.connections.push(connection);
            }
            return;
        }
        let (seq, ack, flags) = if segment.has(ACK) {
            (segment.ack, 0, RST)
        } else {
            (0, segment.seq.wrapping_add(segment.len()), RST | ACK)
        };
        emit(
            endpoints,
            &Segment {
                seq,
                ack,
                flags,
                window: 0,
                mss: None,
                data: &[],
            },
        );
    }

    pub fn address_changed(&mut self) {
        for connection in &mut self.connections {
            if matches!(
                connection.phase,
                Phase::Open | Phase::SynSent | Phase::SynReceived
            ) {
                connection.fail(Errno::EADDRNOTAVAIL);
                self.readiness_generation = self.readiness_generation.wrapping_add(1);
            }
        }
    }

    pub fn poll(&mut self, now: u64, mut emit: impl FnMut(Endpoints, &Segment<'_>) -> bool) {
        self.handles
            .retain(|handle| handle.socket.strong_count() != 0);
        for connection in &mut self.connections {
            let before = connection.readiness();
            if connection
                .listener
                .is_some_and(|id| !self.handles.iter().any(|handle| handle.id == id))
                && !matches!(connection.phase, Phase::Dead(_))
            {
                connection.transmit(connection.next, RST | ACK, &[], &mut emit);
                connection.fail(Errno::ECONNRESET);
            }
            if connection
                .owner
                .as_ref()
                .is_some_and(|(_, weak)| weak.strong_count() == 0)
            {
                connection.owner = None;
                if connection.phase == Phase::Open {
                    connection.receive.clear();
                    connection.ack = true;
                    connection.write_closed = true;
                    connection.deadline = Some(now.saturating_add(CLOSE_MS));
                } else if matches!(connection.phase, Phase::SynSent | Phase::SynReceived) {
                    connection.fail(Errno::ENOTCONN);
                }
            }
            connection.poll(now, &mut emit);
            if before != connection.readiness() {
                self.readiness_generation = self.readiness_generation.wrapping_add(1);
            }
        }
        self.connections.retain(|connection| {
            !matches!(connection.phase, Phase::Dead(_)) || connection.owner.is_some()
        });
    }
}

#[cfg(all(test, host_model))]
#[path = "tcp_tests.rs"]
mod tests;
