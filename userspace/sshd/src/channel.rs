//! One interactive SSH session channel backed by a nonblocking PTY.
use crate::ipc;
use crate::stream::{self, Bytes};
use crate::terminal::{self, Settings};
use crate::transport::{PACKET_LIMIT, Transport};
use crate::wire::{self, Reader};
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use libsaeos::descriptor::{self, POLLIN, POLLOUT, POLLRDHUP, PollFd};
use libsaeos::process::ExitStatus;
use libsaeos::{Errno, Result, time, tty};

const WINDOW: u32 = 64 * 1024;
const MAX_DATA: usize = 32 * 1024;
const LOCAL_CHANNEL: u32 = 0;
const OP_TIMEOUT: u64 = 10 * time::NANOS_PER_SECOND;
const EOF_TIMEOUT: u64 = 5 * time::NANOS_PER_SECOND;
const WRITE_TIMEOUT: u64 = 15 * time::NANOS_PER_SECOND;

struct Channel {
    peer: u32,
    send_window: u32,
    max_data: usize,
    receive_window: u32,
    consumed: u32,
    input: VecDeque<u8>,
    settings: Option<Vec<u8>>,
    input_eof: bool,
    master_writable: bool,
    eof_deadline: Option<u64>,
    resize: Option<tty::WindowSize>,
}

fn checked<T>(value: Option<T>) -> Result<T> {
    value.ok_or(Errno::EINVAL)
}

fn encoded(kind: u8, channel: u32) -> Vec<u8> {
    let mut packet = alloc::vec![kind];
    wire::number(&mut packet, channel);
    packet
}

fn recipient(reader: &mut Reader<'_>) -> Result<()> {
    if reader.number() != Some(LOCAL_CHANNEL) {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

fn reject_channel(transport: &mut Transport, peer: u32, cause: u32, deadline: u64) -> Result<()> {
    let mut reply = encoded(92, peer);
    wire::number(&mut reply, cause);
    wire::string(&mut reply, b"Only one interactive shell is available");
    wire::string(&mut reply, b"");
    transport.send(&reply, deadline)
}

fn global(transport: &mut Transport, packet: &mut Reader<'_>, deadline: u64) -> Result<()> {
    let _name = checked(packet.string(128))?;
    if checked(packet.boolean())? {
        transport.send(&[82], deadline)?;
    }
    Ok(())
}

fn open(transport: &mut Transport, deadline: u64) -> Result<Channel> {
    loop {
        let packet = transport.receive_until(deadline)?;
        let mut reader = Reader::new(&packet.0);
        match checked(reader.byte())? {
            80 => global(transport, &mut reader, deadline)?,
            90 => {
                let kind = checked(reader.string(128))?;
                let peer = checked(reader.number())?;
                let send_window = checked(reader.number())?;
                let max_data = (checked(reader.number())? as usize).min(MAX_DATA);
                if kind == b"session" && max_data != 0 && reader.end().is_some() {
                    let mut confirm = encoded(91, peer);
                    wire::number(&mut confirm, LOCAL_CHANNEL);
                    wire::number(&mut confirm, WINDOW);
                    wire::number(&mut confirm, MAX_DATA as u32);
                    transport.send(&confirm, deadline)?;
                    transport.flush_until(deadline)?;
                    return Ok(Channel {
                        peer,
                        send_window,
                        max_data,
                        receive_window: WINDOW,
                        consumed: 0,
                        input: VecDeque::with_capacity(WINDOW as usize),
                        settings: None,
                        input_eof: false,
                        master_writable: true,
                        eof_deadline: None,
                        resize: None,
                    });
                }
                reject_channel(transport, peer, 3, deadline)?;
            }
            _ => return Err(Errno::EINVAL),
        }
        transport.flush_until(deadline)?;
    }
}

pub fn serve(mut transport: Transport, master: u32, deadline: u64) -> Result<()> {
    let mut channel = open(&mut transport, deadline)?;
    loop {
        let request = transport.receive_until(deadline)?;
        match channel.packet(&mut transport, &request, deadline, false)? {
            Event::Continue => {}
            Event::Close => return transport.flush_until(deadline),
            Event::Start => break,
        }
        transport.flush_until(deadline)?;
    }
    channel.relay(&mut transport, master)
}

enum Event {
    Continue,
    Start,
    Close,
}

impl Channel {
    fn packet(
        &mut self,
        transport: &mut Transport,
        packet: &Bytes,
        deadline: u64,
        active: bool,
    ) -> Result<Event> {
        let mut reader = Reader::new(&packet.0);
        match checked(reader.byte())? {
            80 => global(transport, &mut reader, deadline)?,
            90 => {
                checked(reader.string(128))?;
                reject_channel(transport, checked(reader.number())?, 1, deadline)?;
            }
            93 => {
                recipient(&mut reader)?;
                let credit = checked(reader.number())?;
                checked(reader.end())?;
                self.send_window = self.send_window.checked_add(credit).ok_or(Errno::EINVAL)?;
            }
            94 if active && !self.input_eof => {
                recipient(&mut reader)?;
                let data = checked(reader.string(MAX_DATA))?;
                checked(reader.end())?;
                self.receive_window = self
                    .receive_window
                    .checked_sub(data.len() as u32)
                    .ok_or(Errno::EINVAL)?;
                self.input.extend(data);
            }
            96 => {
                recipient(&mut reader)?;
                checked(reader.end())?;
                self.input_eof = true;
                self.eof_deadline.get_or_insert(time::now() + EOF_TIMEOUT);
            }
            97 => {
                recipient(&mut reader)?;
                checked(reader.end())?;
                transport.send(&encoded(97, self.peer), deadline)?;
                return Ok(Event::Close);
            }
            98 => {
                recipient(&mut reader)?;
                let kind = checked(reader.string(128))?;
                let want_reply = checked(reader.boolean())?;
                let mut started = false;
                let accepted = match kind {
                    b"pty-req" if !active && self.settings.is_none() => {
                        if Settings::parse(reader.rest()).is_some() {
                            self.settings = Some(reader.rest().to_vec());
                            true
                        } else {
                            false
                        }
                    }
                    b"shell" if !active && reader.end().is_some() => {
                        if let Some(settings) = self.settings.take() {
                            let mut request = alloc::vec![ipc::START_SHELL];
                            request.extend_from_slice(&settings);
                            let response = transport.broker(&request, deadline)?;
                            started = response.0 == [1];
                        }
                        started
                    }
                    b"window-change" if active => {
                        if let Some(size) = terminal::size(&mut reader)
                            && reader.end().is_some()
                        {
                            self.resize = Some(size);
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if want_reply {
                    transport.send(
                        &encoded(if accepted { 99 } else { 100 }, self.peer),
                        deadline,
                    )?;
                }
                if started {
                    transport.flush_until(deadline)?;
                    return Ok(Event::Start);
                }
            }
            _ => return Err(Errno::EINVAL),
        }
        Ok(Event::Continue)
    }

    fn write_input(&mut self, master: u32, transport: &mut Transport, deadline: u64) -> Result<()> {
        if self.master_writable && !self.input.is_empty() {
            match stream::write(master, self.input.as_slices().0) {
                Ok(count) => {
                    self.input.drain(..count);
                    self.consumed += count as u32;
                }
                Err(Errno::EAGAIN | Errno::EINTR) => {}
                Err(Errno::EIO) => {
                    self.master_writable = false;
                    self.input.clear();
                }
                Err(error) => return Err(error),
            }
        }
        if self.master_writable
            && self.consumed != 0
            && transport.pending() < PACKET_LIMIT
            && (self.input.is_empty() || self.consumed >= WINDOW / 4)
        {
            let mut adjustment = encoded(93, self.peer);
            wire::number(&mut adjustment, self.consumed);
            transport.send(&adjustment, deadline)?;
            self.receive_window += core::mem::take(&mut self.consumed);
        }
        Ok(())
    }

    fn relay(&mut self, transport: &mut Transport, master: u32) -> Result<()> {
        let mut output = alloc::vec![0; 8192];
        let mut blocked_since = None;
        loop {
            let now = time::now();
            let deadline = now + OP_TIMEOUT;
            let before = transport.pending();
            transport.flush()?;
            if transport.pending() == 0 || transport.pending() < before {
                blocked_since = None;
            } else if now - *blocked_since.get_or_insert(now) >= WRITE_TIMEOUT {
                return Err(Errno::ETIMEDOUT);
            }
            let reading_network = transport.pending() < PACKET_LIMIT;
            if reading_network && let Some(packet) = transport.receive(deadline)? {
                if matches!(
                    self.packet(transport, &packet, deadline, true)?,
                    Event::Close
                ) {
                    return transport.flush_until(deadline);
                }
                if let Some(size) = self.resize.take() {
                    tty::set_window_size(master, size)?;
                }
            }
            self.write_input(master, transport, deadline)?;

            let count = output
                .len()
                .min(self.max_data)
                .min(self.send_window as usize);
            let reading_pty = count != 0 && transport.pending() < PACKET_LIMIT;
            if reading_pty {
                match stream::read(master, &mut output[..count]) {
                    Ok(0) | Err(Errno::EIO) => return self.exit(transport, deadline),
                    Ok(bytes) => {
                        let mut data = encoded(94, self.peer);
                        wire::string(&mut data, &output[..bytes]);
                        transport.send(&data, deadline)?;
                        self.send_window -= bytes as u32;
                    }
                    Err(Errno::EAGAIN | Errno::EINTR) => {}
                    Err(error) => return Err(error),
                }
            }
            if self.eof_deadline.is_some_and(|end| now >= end) {
                transport.send(&encoded(97, self.peer), deadline)?;
                return transport.flush_until(deadline);
            }
            let mut network = if reading_network {
                POLLIN | POLLRDHUP
            } else {
                0
            };
            if transport.pending() != 0 {
                network |= POLLOUT;
            }
            let mut pty = if reading_pty { POLLIN } else { 0 };
            if !self.input.is_empty() && self.master_writable {
                pty |= POLLOUT;
            }
            let mut entries = [
                PollFd::new(transport.fd(), network),
                PollFd::new(if pty != 0 { master as i32 } else { -1 }, pty),
                PollFd::new(transport.broker_fd(), 0),
            ];
            match descriptor::poll(&mut entries, 100) {
                Ok(_) | Err(Errno::EINTR) => {}
                Err(error) => return Err(error),
            }
            if entries[2].revents != 0 {
                return Err(Errno::EPIPE);
            }
        }
    }

    fn exit(&self, transport: &mut Transport, deadline: u64) -> Result<()> {
        let response = transport.broker(&[ipc::SHELL_STATUS], deadline)?;
        let status = ExitStatus(i32::from_be_bytes(checked(
            response.0.as_slice().try_into().ok(),
        )?));
        let mut exit = encoded(98, self.peer);
        if let Some(signal) = status.signal() {
            wire::string(&mut exit, b"exit-signal");
            exit.push(0);
            let name = match signal {
                1 => b"HUP".as_slice(),
                2 => b"INT",
                9 => b"KILL",
                11 => b"SEGV",
                _ => b"TERM",
            };
            wire::string(&mut exit, name);
            exit.push(0); // core dumped
            wire::string(&mut exit, b"");
            wire::string(&mut exit, b"");
        } else {
            wire::string(&mut exit, b"exit-status");
            exit.push(0);
            wire::number(&mut exit, status.code().unwrap_or(255) as u32);
        }
        transport.send(&exit, deadline)?;
        transport.send(&encoded(96, self.peer), deadline)?;
        transport.send(&encoded(97, self.peer), deadline)?;
        transport.flush_until(deadline)?;
        // Allow TCP to deliver the close, and accept the channel close ack.
        let deadline = deadline.min(time::now() + 2 * time::NANOS_PER_SECOND);
        while let Ok(packet) = transport.receive_until(deadline) {
            if packet.0 == [97, 0, 0, 0, 0] {
                break;
            }
        }
        Ok(())
    }
}
