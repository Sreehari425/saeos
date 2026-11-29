//! SSH identification, packet framing, and strict key transitions.
use crate::crypto::{PacketKey, Secret, TAG_SIZE};
use crate::ipc;
use crate::stream::{self, Bytes, Frame};
use crate::wire::{self, Reader};
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use libsaeos::descriptor::{POLLIN, POLLOUT};
use libsaeos::io::File;
use libsaeos::{Errno, Result, time};

pub const PACKET_LIMIT: usize = 40 * 1024;
const BACKLOG_LIMIT: usize = 128 * 1024;
const OUT_LIMIT: usize = 2 * PACKET_LIMIT;
const KEY_BYTES: u64 = 1 << 30;
const KEY_PACKETS: u32 = 1 << 24;
const KEY_AGE: u64 = 3600 * time::NANOS_PER_SECOND;
const KEX_TIMEOUT: u64 = 10 * time::NANOS_PER_SECOND;

pub struct Entropy(File);

impl Entropy {
    pub fn open() -> Result<Self> {
        let file = File::open("/dev/urandom")?;
        libsaeos::descriptor::set_close_on_exec(file.fd(), true)?;
        Ok(Self(file))
    }

    pub fn fill(&mut self, mut buffer: &mut [u8], deadline: u64) -> Result<()> {
        while !buffer.is_empty() {
            match self.0.read(buffer) {
                Ok(0) => return Err(Errno::EIO),
                Ok(count) => buffer = &mut buffer[count..],
                Err(Errno::EAGAIN | Errno::EINTR) => {
                    let now = time::now();
                    if now >= deadline {
                        return Err(Errno::ETIMEDOUT);
                    }
                    time::sleep_until(deadline.min(now + 10_000_000));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Direction {
    key: Option<PacketKey>,
    seq: u32,
    bytes: u64,
}

impl Direction {
    fn set(&mut self, raw: Secret<64>) {
        self.key = Some(PacketKey::new(raw));
        self.seq = 0;
        self.bytes = 0;
    }

    fn advance(&mut self, length: usize) -> Result<()> {
        self.seq = self.seq.checked_add(1).ok_or(Errno::EIO)?;
        self.bytes += length as u64;
        // Leave space to complete an in-flight rekey, with a hard ceiling.
        if self.bytes > KEY_BYTES + BACKLOG_LIMIT as u64 || self.seq > KEY_PACKETS + 1024 {
            return Err(Errno::EIO);
        }
        Ok(())
    }

    fn rekey(&self) -> bool {
        self.bytes >= KEY_BYTES || self.seq >= KEY_PACKETS
    }
}

pub struct Transport {
    fd: u32,
    request: u32,
    reply: u32,
    entropy: Entropy,
    client: Vec<u8>,
    incoming: Direction,
    outgoing: Direction,
    key_since: u64,
    frame: Frame,
    frame_length: usize,
    output: Vec<u8>,
    cursor: usize,
    deferred: VecDeque<Bytes>,
    deferred_bytes: usize,
}

impl Transport {
    pub fn connect(fd: u32, request: u32, reply: u32, deadline: u64) -> Result<Self> {
        stream::write_until(fd, wire::IDENT, deadline)?;
        stream::write_until(fd, b"\r\n", deadline)?;
        let mut client = Vec::new();
        while client.len() < 255 {
            let mut byte = [0];
            stream::read_until(fd, &mut byte, deadline)?;
            client.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }
        if !client.ends_with(b"\r\n") {
            return Err(Errno::EINVAL);
        }
        client.truncate(client.len() - 2);
        if !wire::ident_valid(&client) {
            return Err(Errno::EINVAL);
        }
        let mut transport = Self {
            fd,
            request,
            reply,
            entropy: Entropy::open()?,
            client,
            incoming: Direction::default(),
            outgoing: Direction::default(),
            key_since: 0,
            frame: Frame::default(),
            frame_length: 0,
            output: Vec::new(),
            cursor: 0,
            deferred: VecDeque::new(),
            deferred_bytes: 0,
        };
        transport.exchange(None, deadline)?;
        Ok(transport)
    }

    pub fn fd(&self) -> i32 {
        self.fd as i32
    }

    pub fn broker_fd(&self) -> i32 {
        self.reply as i32
    }

    pub fn broker(&self, message: &[u8], deadline: u64) -> Result<Bytes> {
        ipc::call(self.request, self.reply, message, deadline)
    }

    pub fn pending(&self) -> usize {
        self.output.len() - self.cursor
    }

    pub fn send(&mut self, payload: &[u8], deadline: u64) -> Result<()> {
        if payload.is_empty() || payload.len() + 32 > PACKET_LIMIT {
            return Err(Errno::EMSGSIZE);
        }
        let encrypted = self.outgoing.key.is_some();
        let overhead = if encrypted { 1 } else { 5 };
        let aligned = (payload.len() + overhead + 4).next_multiple_of(8);
        let padding = aligned - payload.len() - overhead;
        let length = 1 + payload.len() + padding;
        let total = length + 4 + if encrypted { TAG_SIZE } else { 0 };
        if self.pending() + total > OUT_LIMIT {
            return Err(Errno::ENOSPC);
        }
        if self.cursor != 0 {
            self.output.drain(..self.cursor);
            self.cursor = 0;
        }
        let mut pad = [0; 12];
        self.entropy.fill(&mut pad[..padding], deadline)?;
        let start = self.output.len();
        self.output
            .extend_from_slice(&(length as u32).to_be_bytes());
        self.output.push(padding as u8);
        self.output.extend_from_slice(payload);
        self.output.extend_from_slice(&pad[..padding]);
        if let Some(key) = &self.outgoing.key {
            let tag = key.seal(self.outgoing.seq, &mut self.output[start..]);
            self.output.extend_from_slice(&tag);
        }
        self.outgoing.advance(total)
    }

    pub fn flush(&mut self) -> Result<()> {
        while self.pending() != 0 {
            match stream::write(self.fd, &self.output[self.cursor..]) {
                Ok(0) => return Err(Errno::EPIPE),
                Ok(count) => self.cursor += count,
                Err(Errno::EAGAIN) => return Ok(()),
                Err(Errno::EINTR) => continue,
                Err(error) => return Err(error),
            }
        }
        self.output.clear();
        self.cursor = 0;
        Ok(())
    }

    pub fn flush_until(&mut self, deadline: u64) -> Result<()> {
        loop {
            self.flush()?;
            if self.pending() == 0 {
                return Ok(());
            }
            stream::wait(self.fd, POLLOUT, deadline)?;
        }
    }

    fn read_raw(&mut self) -> Result<Option<Bytes>> {
        let key = &self.incoming.key;
        let protected = key.is_some();
        let tag_size = if protected { TAG_SIZE } else { 0 };
        if self.frame_length == 0 {
            if !self.frame.fill(self.fd, 4)? {
                return Ok(None);
            }
            let header = self.frame.header();
            let length = if let Some(key) = key {
                key.length(self.incoming.seq, header)
            } else {
                header
            };
            let body = u32::from_be_bytes(length) as usize;
            let aligned = body + if protected { 0 } else { 4 };
            if body < 6 || body > PACKET_LIMIT - 4 - tag_size || !aligned.is_multiple_of(8) {
                return Err(Errno::EINVAL);
            }
            self.frame_length = 4 + body + tag_size;
        }
        if !self.frame.fill(self.fd, self.frame_length)? {
            return Ok(None);
        }
        let mut frame = self.frame.take();
        let length = core::mem::take(&mut self.frame_length);
        if let Some(key) = key {
            let (packet, tag) = frame.0.split_at_mut(length - TAG_SIZE);
            if !key.open(self.incoming.seq, packet, tag) {
                return Err(Errno::EIO);
            }
        }
        self.incoming.advance(length)?;
        let padding = frame.0[4] as usize;
        if padding < 4 || 5 + padding >= length - tag_size {
            return Err(Errno::EINVAL);
        }
        let end = length - tag_size - padding;
        let payload = Bytes(frame.0[5..end].to_vec());
        Ok(Some(payload))
    }

    fn read_raw_until(&mut self, deadline: u64) -> Result<Bytes> {
        loop {
            if time::now() >= deadline {
                return Err(Errno::ETIMEDOUT);
            }
            if let Some(packet) = self.read_raw()? {
                return Ok(packet);
            }
            stream::wait(self.fd, POLLIN, deadline)?;
        }
    }

    fn exchange(&mut self, peer: Option<Bytes>, limit: u64) -> Result<()> {
        let deadline = limit.min(time::now() + KEX_TIMEOUT);
        let initial = self.key_since == 0;
        let mut request = alloc::vec![ipc::KEX_BEGIN];
        wire::string(&mut request, &self.client);
        let proposal = self.broker(&request, deadline)?;
        if proposal.0.first() != Some(&20) {
            return Err(Errno::EIO);
        }
        self.send(&proposal.0, deadline)?;
        self.flush_until(deadline)?;

        let client_proposal = if let Some(peer) = peer {
            peer
        } else {
            loop {
                let packet = self.read_raw_until(deadline)?;
                if packet.0[0] == 20 {
                    break packet;
                }
                if initial || packet.0[0] == 1 {
                    return Err(Errno::EINVAL);
                }
                self.deferred_bytes += packet.0.len();
                if self.deferred_bytes > BACKLOG_LIMIT {
                    return Err(Errno::ENOSPC);
                }
                self.deferred.push_back(packet);
            }
        };
        let negotiated =
            wire::negotiate(&client_proposal.0, initial).ok_or(Errno::EPROTONOSUPPORT)?;
        if negotiated.discard_guess {
            let discarded = self.read_raw_until(deadline)?;
            if !(30..=49).contains(&discarded.0[0]) {
                return Err(Errno::EINVAL);
            }
        }
        let client_key = self.read_raw_until(deadline)?;
        let mut exchange = Reader::new(&client_key.0);
        let point = parse_client_key(&mut exchange).ok_or(Errno::EINVAL)?;

        let mut request = alloc::vec![ipc::KEX_FINISH];
        wire::string(&mut request, &client_proposal.0);
        request.extend_from_slice(point);
        let response = self.broker(&request, deadline)?;
        let mut response = Reader::new(&response.0);
        let c2s = Secret(*response.array::<64>().ok_or(Errno::EIO)?);
        let s2c = Secret(*response.array::<64>().ok_or(Errno::EIO)?);
        if response.rest().first() != Some(&31) {
            return Err(Errno::EIO);
        }
        self.send(response.rest(), deadline)?;
        self.send(&[21], deadline)?;
        self.flush_until(deadline)?;
        self.outgoing.set(s2c);
        let newkeys = self.read_raw_until(deadline)?;
        if newkeys.0 != [21] {
            return Err(Errno::EINVAL);
        }
        self.incoming.set(c2s);
        self.key_since = time::now().max(1);

        if negotiated.ext_info {
            let mut extension = alloc::vec![7];
            wire::number(&mut extension, 1);
            wire::string(&mut extension, b"server-sig-algs");
            wire::string(&mut extension, wire::KEY_ALG);
            self.send(&extension, deadline)?;
            self.flush_until(deadline)?;
        }
        Ok(())
    }

    pub fn receive(&mut self, deadline: u64) -> Result<Option<Bytes>> {
        if self.deferred.is_empty()
            && (self.incoming.rekey()
                || self.outgoing.rekey()
                || time::now().saturating_sub(self.key_since) >= KEY_AGE)
        {
            self.exchange(None, deadline)?;
        }
        for _ in 0..8 {
            let packet = if let Some(packet) = self.deferred.pop_front() {
                self.deferred_bytes -= packet.0.len();
                packet
            } else if let Some(packet) = self.read_raw()? {
                packet
            } else {
                break;
            };
            match packet.0[0] {
                1 => return Err(Errno::EPIPE),
                2 | 3 | 4 | 7 => {}
                20 => self.exchange(Some(packet), deadline)?,
                21..=49 => return Err(Errno::EINVAL),
                _ => return Ok(Some(packet)),
            }
        }
        Ok(None)
    }

    pub fn receive_until(&mut self, deadline: u64) -> Result<Bytes> {
        loop {
            if time::now() >= deadline {
                return Err(Errno::ETIMEDOUT);
            }
            if let Some(packet) = self.receive(deadline)? {
                return Ok(packet);
            }
            stream::wait(self.fd, POLLIN, deadline)?;
        }
    }
}

fn parse_client_key<'a>(reader: &mut Reader<'a>) -> Option<&'a [u8; 32]> {
    if reader.byte()? != 30 {
        return None;
    }
    let point = reader.string(32)?.try_into().ok()?;
    reader.end()?;
    Some(point)
}
