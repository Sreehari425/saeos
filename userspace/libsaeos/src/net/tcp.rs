use super::{AF_INET, POLL_NS, address_bytes};
use crate::errno::{Errno, Result, check};
use crate::{raw, time};
use core::net::{Ipv4Addr, SocketAddrV4};

const NONBLOCK: u64 = 0x800;
const CLOEXEC: u64 = crate::descriptor::O_CLOEXEC as u64;

struct Socket(u32);

impl Socket {
    fn new() -> Result<Self> {
        let result = unsafe { raw::syscall3(raw::nr::SOCKET, AF_INET, 1 | NONBLOCK | CLOEXEC, 6) };
        Ok(Self(check(result)? as u32))
    }

    fn address_call(&self, call: u64, address: SocketAddrV4) -> Result<()> {
        let addr = address_bytes(address);
        check(unsafe {
            raw::syscall3(call, self.0.into(), addr.as_ptr() as u64, addr.len() as u64)
        })
        .map(|_| ())
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        raw::close(self.0);
    }
}

fn retry<T>(deadline: u64, mut operation: impl FnMut() -> Result<T>) -> Result<T> {
    loop {
        let now = time::now();
        if now >= deadline {
            return Err(Errno::ETIMEDOUT);
        }
        match operation() {
            Err(Errno::EAGAIN) => time::sleep_until(deadline.min(now.saturating_add(POLL_NS))),
            result => return result,
        }
    }
}

pub struct TcpStream(Socket);

impl TcpStream {
    pub fn connect_until(address: SocketAddrV4, deadline: u64) -> Result<Self> {
        let socket = Socket::new()?;
        retry(deadline, || {
            match socket.address_call(raw::nr::CONNECT, address) {
                Ok(()) | Err(Errno::EISCONN) => Ok(()),
                Err(Errno::EINPROGRESS | Errno::EALREADY) => Err(Errno::EAGAIN),
                Err(error) => Err(error),
            }
        })?;
        Ok(Self(socket))
    }

    pub fn fd(&self) -> u32 {
        self.0.0
    }

    pub fn read(&self, bytes: &mut [u8]) -> Result<usize> {
        check(raw::read(self.fd(), bytes)).map(|n| n as usize)
    }

    pub fn write(&self, bytes: &[u8]) -> Result<usize> {
        check(raw::write(self.fd(), bytes)).map(|n| n as usize)
    }

    pub fn read_until(&self, bytes: &mut [u8], deadline: u64) -> Result<usize> {
        retry(deadline, || self.read(bytes))
    }

    pub fn write_all_until(&self, mut bytes: &[u8], deadline: u64) -> Result<()> {
        while !bytes.is_empty() {
            let count = retry(deadline, || self.write(bytes))?;
            if count == 0 {
                return Err(Errno::EIO);
            }
            bytes = &bytes[count..];
        }
        Ok(())
    }

    pub fn shutdown_write(&self) -> Result<()> {
        check(unsafe { raw::syscall3(raw::nr::SHUTDOWN, self.fd().into(), 1, 0) }).map(|_| ())
    }
}

pub struct TcpListener(Socket);

impl TcpListener {
    pub fn fd(&self) -> u32 {
        self.0.0
    }

    pub fn bind(address: SocketAddrV4, backlog: u32) -> Result<Self> {
        let socket = Socket::new()?;
        socket.address_call(raw::nr::BIND, address)?;
        check(unsafe { raw::syscall3(raw::nr::LISTEN, socket.0.into(), backlog.into(), 0) })?;
        Ok(Self(socket))
    }

    pub fn accept(&self) -> Result<(TcpStream, SocketAddrV4)> {
        let mut addr = [0; 16];
        let mut len = addr.len() as u32;
        let result = unsafe {
            raw::syscall6(
                raw::nr::ACCEPT4,
                [
                    self.0.0.into(),
                    addr.as_mut_ptr() as u64,
                    &raw mut len as u64,
                    NONBLOCK | CLOEXEC,
                    0,
                    0,
                ],
            )
        };
        let socket = Socket(check(result)? as u32);
        if len != 16 || u64::from(u16::from_le_bytes([addr[0], addr[1]])) != AF_INET {
            return Err(Errno::EIO);
        }
        let ip = Ipv4Addr::new(addr[4], addr[5], addr[6], addr[7]);
        let port = u16::from_be_bytes([addr[2], addr[3]]);
        Ok((TcpStream(socket), SocketAddrV4::new(ip, port)))
    }

    pub fn accept_until(&self, deadline: u64) -> Result<(TcpStream, SocketAddrV4)> {
        retry(deadline, || self.accept())
    }
}
