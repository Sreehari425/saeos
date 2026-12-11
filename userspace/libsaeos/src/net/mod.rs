//! IPv4 stream and datagram sockets and a small userspace DNS resolver.

mod dns;
pub mod probe;
mod tcp;

pub use tcp::{TcpListener, TcpStream};

use crate::errno::{Errno, Result, check};
use crate::{fs, io, raw, time};
use core::fmt;
use core::net::{Ipv4Addr, SocketAddrV4};

const AF_INET: u64 = 2;
const SOCK_DGRAM_NONBLOCK: u64 = 2 | 0x800;
const POLL_NS: u64 = 10 * time::NANOS_PER_MILLISECOND;

pub struct DatagramSocket(u32);

fn address_bytes(address: SocketAddrV4) -> [u8; 16] {
    let mut buf = [0; 16];
    buf[..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    buf[2..4].copy_from_slice(&address.port().to_be_bytes());
    buf[4..8].copy_from_slice(&address.ip().octets());
    buf
}

impl DatagramSocket {
    fn open(protocol: u64) -> Result<Self> {
        let result =
            unsafe { raw::syscall3(raw::nr::SOCKET, AF_INET, SOCK_DGRAM_NONBLOCK, protocol) };
        Ok(Self(check(result)? as u32))
    }

    pub fn udp() -> Result<Self> {
        Self::open(17)
    }

    pub fn echo() -> Result<Self> {
        Self::open(1)
    }

    pub fn bind(&self, address: SocketAddrV4) -> Result<()> {
        let addr = address_bytes(address);
        let result = unsafe {
            raw::syscall3(
                raw::nr::BIND,
                self.0.into(),
                addr.as_ptr() as u64,
                addr.len() as u64,
            )
        };
        check(result).map(|_| ())
    }

    pub fn send_to(&self, address: SocketAddrV4, bytes: &[u8]) -> Result<usize> {
        let addr = address_bytes(address);
        let result = unsafe {
            raw::syscall6(
                raw::nr::SENDTO,
                [
                    self.0.into(),
                    bytes.as_ptr() as u64,
                    bytes.len() as u64,
                    0,
                    addr.as_ptr() as u64,
                    addr.len() as u64,
                ],
            )
        };
        check(result).map(|count| count as usize)
    }

    pub fn recv_from(&self, bytes: &mut [u8]) -> Result<(usize, SocketAddrV4)> {
        let mut addr = [0; 16];
        let mut len = addr.len() as u32;
        let result = unsafe {
            raw::syscall6(
                raw::nr::RECVFROM,
                [
                    self.0.into(),
                    bytes.as_mut_ptr() as u64,
                    bytes.len() as u64,
                    0,
                    addr.as_mut_ptr() as u64,
                    &raw mut len as u64,
                ],
            )
        };
        let count = check(result)? as usize;
        if len != 16 || u64::from(u16::from_le_bytes([addr[0], addr[1]])) != AF_INET {
            return Err(Errno::EIO);
        }
        let ip = Ipv4Addr::new(addr[4], addr[5], addr[6], addr[7]);
        let port = u16::from_be_bytes([addr[2], addr[3]]);
        Ok((count, SocketAddrV4::new(ip, port)))
    }

    /// Poll this nonblocking socket with sleeps until a datagram arrives or time runs out.
    pub fn recv_until(
        &self,
        bytes: &mut [u8],
        deadline: u64,
    ) -> Result<Option<(usize, SocketAddrV4)>> {
        loop {
            let now = time::now();
            let delay = probe::remaining(now, deadline, POLL_NS);
            if delay == 0 {
                return Ok(None);
            }
            match self.recv_from(bytes) {
                Ok(packet) => return Ok(Some(packet)),
                Err(Errno::EAGAIN) => time::sleep_until(now.saturating_add(delay)),
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for DatagramSocket {
    fn drop(&mut self) {
        raw::close(self.0);
    }
}

#[derive(Debug)]
pub enum LookupError {
    InvalidName,
    NoServers,
    NoAddress,
    Timeout,
    Truncated,
    AliasLimit,
    Network(Errno),
    Entropy(Errno),
}

impl fmt::Display for LookupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName => f.write_str("invalid IPv4 address or DNS name"),
            Self::NoServers => f.write_str("no DNS servers configured"),
            Self::NoAddress => f.write_str("name has no IPv4 address"),
            Self::Timeout => f.write_str("DNS lookup timed out"),
            Self::Truncated => f.write_str("DNS response truncated, TCP required"),
            Self::AliasLimit => f.write_str("too many DNS aliases"),
            Self::Network(error) => write!(f, "{error}"),
            Self::Entropy(error) => write!(f, "DNS needs random bytes: {error}"),
        }
    }
}

fn random_u16(file: &mut io::File) -> core::result::Result<u16, LookupError> {
    let mut data = [0; 2];
    let mut filled = 0;
    while filled < data.len() {
        let n = file
            .read(&mut data[filled..])
            .map_err(LookupError::Entropy)?;
        if n == 0 {
            return Err(LookupError::Entropy(Errno::EIO));
        }
        filled += n;
    }
    Ok(u16::from_ne_bytes(data))
}

fn dns_query(
    random: &mut io::File,
    name: &dns::Name,
    server: Ipv4Addr,
) -> core::result::Result<dns::Answer, LookupError> {
    let socket = DatagramSocket::udp().map_err(LookupError::Network)?;
    let mut bound = false;
    for _ in 0..8 {
        let port = 49152 + (random_u16(random)? & 0x3fff);
        match socket.bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)) {
            Ok(()) => {
                bound = true;
                break;
            }
            Err(Errno::EADDRINUSE) => continue,
            Err(error) => return Err(LookupError::Network(error)),
        }
    }
    if !bound {
        return Err(LookupError::Network(Errno::EADDRINUSE));
    }
    let id = random_u16(random)?;
    let destination = SocketAddrV4::new(server, 53);
    socket
        .send_to(
            destination,
            &dns::query(name, id).map_err(|_| LookupError::Network(Errno::ENOMEM))?,
        )
        .map_err(LookupError::Network)?;
    let deadline = time::now().saturating_add(1500 * time::NANOS_PER_MILLISECOND);
    let mut buf = [0; 1472];
    while let Some((count, sender)) = socket
        .recv_until(&mut buf, deadline)
        .map_err(LookupError::Network)?
    {
        if sender == destination
            && let Some(reply) = dns::answer(&buf[..count], id, name)
        {
            return Ok(reply);
        }
    }
    Err(LookupError::Timeout)
}

pub fn resolve_ipv4(host: &str) -> core::result::Result<Ipv4Addr, LookupError> {
    if let Ok(address) = host.parse() {
        return Ok(address);
    }
    let mut current = dns::Name::parse(host).ok_or(LookupError::InvalidName)?;
    let config = match fs::read_to_string("/proc/netcfg") {
        Ok(config) => config,
        Err(Errno::ENOENT) => return Err(LookupError::NoServers),
        Err(error) => return Err(LookupError::Network(error)),
    };
    let mut servers = config
        .lines()
        .filter_map(|line| line.strip_prefix("nameserver "))
        .filter_map(|value| value.parse::<Ipv4Addr>().ok())
        .take(2)
        .peekable();
    if servers.peek().is_none() {
        return Err(LookupError::NoServers);
    }
    let mut random = io::File::open("/dev/urandom").map_err(LookupError::Entropy)?;
    let mut visited = [None; 9];
    for step in 0..=8 {
        if visited.contains(&Some(current)) {
            return Err(LookupError::AliasLimit);
        }
        visited[step] = Some(current);
        let mut last_error = LookupError::Timeout;
        let mut alias = None;
        for server in servers.clone() {
            match dns_query(&mut random, &current, server) {
                Ok(dns::Answer::Address(address)) => return Ok(address),
                Ok(dns::Answer::Alias(target)) => {
                    alias = Some(target);
                    break;
                }
                Ok(dns::Answer::Negative) => return Err(LookupError::NoAddress),
                Ok(dns::Answer::Truncated) => last_error = LookupError::Truncated,
                Ok(dns::Answer::Retry) => last_error = LookupError::NoAddress,
                Ok(dns::Answer::NoMemory) => return Err(LookupError::Network(Errno::ENOMEM)),
                Err(error @ LookupError::Entropy(_)) => return Err(error),
                Err(error) => last_error = error,
            }
        }
        let Some(target) = alias else {
            return Err(last_error);
        };
        current = target;
    }
    Err(LookupError::AliasLimit)
}
