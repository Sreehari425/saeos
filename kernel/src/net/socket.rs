use crate::fs::errno::{Errno, FsResult};
use crate::fs::inode::{Inode, InodeKind, Stat};
#[cfg(host_model)]
use crate::fs::lock::Mutex;
#[cfg(not(host_model))]
use crate::sync::IrqSpinMutex as Mutex;
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
use core::net::{Ipv4Addr, SocketAddrV4};

const MAX_SOCKETS: usize = 32;
const MAX_RECEIVE: usize = 8;
const FIRST_EPHEMERAL: u16 = 49152;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Udp,
    Echo,
}

struct Received {
    source: SocketAddrV4,
    data: Vec<u8>,
}

pub struct Socket {
    pub kind: Kind,
    received: Mutex<VecDeque<Received>>,
}

impl Socket {
    /// Commit the receive only after the destination accepts the entire copy.
    pub fn receive<T>(&self, copy: impl FnOnce(SocketAddrV4, &[u8]) -> FsResult<T>) -> FsResult<T> {
        let mut queue = self.received.lock();
        let next = queue.front().ok_or(Errno::EAGAIN)?;
        let result = copy(next.source, &next.data)?;
        queue.pop_front();
        Ok(result)
    }

    pub fn enqueue(&self, source: SocketAddrV4, bytes: &[u8]) -> bool {
        let mut queue = self.received.lock();
        if queue.len() == MAX_RECEIVE {
            return false;
        }
        queue.push_back(Received {
            source,
            data: bytes.to_vec(),
        });
        true
    }
}

impl Inode for Socket {
    fn stat(&self) -> Stat {
        Stat {
            ino: 0,
            fs_id: 0,
            kind: InodeKind::Socket,
            size: 0,
            nlink: 1,
            mtime_ns: 0,
            permissions: crate::fs::credentials::Permissions::root(0o666),
        }
    }

    fn seekable(&self) -> bool {
        false
    }

    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> FsResult<usize> {
        Err(Errno::EOPNOTSUPP)
    }

    fn write_at(&self, _offset: u64, _buf: &[u8]) -> FsResult<usize> {
        Err(Errno::EOPNOTSUPP)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Entry {
    socket: Weak<Socket>,
    kind: Kind,
    port: u16,
    address: Ipv4Addr,
}

pub struct Sockets {
    entries: Vec<Entry>,
    ephemeral: u16,
    identifier: u16,
}

impl Default for Sockets {
    fn default() -> Self {
        Self::new()
    }
}

impl Sockets {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            ephemeral: FIRST_EPHEMERAL,
            identifier: 1,
        }
    }

    fn reap(&mut self) {
        self.entries
            .retain(|entry| entry.socket.strong_count() != 0);
    }

    pub fn open(&mut self, kind: Kind) -> FsResult<Arc<Socket>> {
        self.reap();
        if self.entries.len() == MAX_SOCKETS {
            return Err(Errno::ENOBUFS);
        }
        let socket = Arc::new(Socket {
            kind,
            received: Mutex::new(VecDeque::new()),
        });
        let port = if kind == Kind::Echo {
            self.allocate(Kind::Echo)?
        } else {
            0
        };
        self.entries.push(Entry {
            socket: Arc::downgrade(&socket),
            kind,
            port,
            address: Ipv4Addr::UNSPECIFIED,
        });
        Ok(socket)
    }

    fn allocate(&mut self, kind: Kind) -> FsResult<u16> {
        for _ in 0..=MAX_SOCKETS {
            let next = match kind {
                Kind::Udp => &mut self.ephemeral,
                Kind::Echo => &mut self.identifier,
            };
            let candidate = *next;
            *next = next.checked_add(1).unwrap_or(if kind == Kind::Udp {
                FIRST_EPHEMERAL
            } else {
                1
            });
            if !self
                .entries
                .iter()
                .any(|entry| entry.kind == kind && entry.port == candidate)
            {
                return Ok(candidate);
            }
        }
        Err(Errno::ENOBUFS)
    }

    fn index(&self, socket: &Arc<Socket>) -> FsResult<usize> {
        self.entries
            .iter()
            .position(|entry| core::ptr::eq(entry.socket.as_ptr(), Arc::as_ptr(socket)))
            .ok_or(Errno::ENOTSOCK)
    }

    pub fn bind(&mut self, socket: &Arc<Socket>, address: SocketAddrV4) -> FsResult<()> {
        self.reap();
        let index = self.index(socket)?;
        if socket.kind != Kind::Udp || self.entries[index].port != 0 {
            return Err(Errno::EINVAL);
        }
        let port = match address.port() {
            0 => self.allocate(Kind::Udp)?,
            // Reserved for the kernel DHCP client.
            68 => return Err(Errno::EADDRINUSE),
            port if self
                .entries
                .iter()
                .any(|entry| entry.kind == Kind::Udp && entry.port == port) =>
            {
                return Err(Errno::EADDRINUSE);
            }
            port => port,
        };
        self.entries[index].port = port;
        self.entries[index].address = *address.ip();
        Ok(())
    }

    pub fn local(&mut self, socket: &Arc<Socket>, address: Ipv4Addr) -> FsResult<u16> {
        let index = self.index(socket)?;
        if !self.entries[index].address.is_unspecified() && self.entries[index].address != address {
            return Err(Errno::EADDRNOTAVAIL);
        }
        if self.entries[index].port == 0 {
            self.reap();
            let index = self.index(socket)?;
            self.entries[index].port = self.allocate(socket.kind)?;
        }
        Ok(self.entries[self.index(socket)?].port)
    }

    pub fn destination(&self, kind: Kind, address: Ipv4Addr, port: u16) -> Option<Arc<Socket>> {
        if port == 0 {
            return None;
        }
        self.entries
            .iter()
            .find(|entry| {
                entry.kind == kind
                    && entry.port == port
                    && (entry.address.is_unspecified() || entry.address == address)
            })?
            .socket
            .upgrade()
    }
}
