//! Pathname UNIX stream sockets for local application IPC.
use super::credentials::Permissions;
use super::file::OpenFile;
use super::inode::{Inode, InodeKind, Stat};
use super::readiness::*;
use super::{Errno, FsResult};
use crate::sync::IrqSpinMutex;
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
use core::ops::ControlFlow;

pub const MAX_MESSAGE: usize = 16 * 1024;
const MAX_CHUNKS: usize = 16;
const MAX_BACKLOG: usize = 16;

pub(crate) struct Address {
    pub socket: Weak<Socket>,
    stat: Stat,
    permissions: super::lock::Mutex<Permissions>,
}

impl Address {
    pub fn new(socket: &Arc<Socket>, stat: Stat) -> Self {
        Self {
            socket: Arc::downgrade(socket),
            permissions: super::lock::Mutex::new(stat.permissions),
            stat,
        }
    }
}

impl Inode for Address {
    fn stat(&self) -> Stat {
        Stat {
            permissions: self.permissions(),
            ..self.stat
        }
    }
    fn permissions(&self) -> Permissions {
        *self.permissions.lock()
    }
    fn update_permissions(
        &self,
        change: &dyn Fn(&mut Permissions) -> FsResult<()>,
    ) -> FsResult<()> {
        change(&mut self.permissions.lock())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Chunk {
    bytes: Vec<u8>,
    offset: usize,
    rights: Vec<Arc<OpenFile>>,
}

struct Queue {
    chunks: VecDeque<Chunk>,
    reader: bool,
    writer: bool,
}

impl Queue {
    fn new() -> Self {
        Self {
            chunks: VecDeque::with_capacity(MAX_CHUNKS),
            reader: true,
            writer: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeerCred {
    pub pid: u32,
    pub uid: u32,
    pub gid: u32,
}

struct Connection {
    incoming: Arc<IrqSpinMutex<Queue>>,
    outgoing: Arc<IrqSpinMutex<Queue>>,
    peer_cred: PeerCred,
}

impl Drop for Connection {
    fn drop(&mut self) {
        let chunks = {
            let mut queue = self.incoming.lock();
            queue.reader = false;
            core::mem::take(&mut queue.chunks)
        };
        self.outgoing.lock().writer = false;
        drop(chunks);
        crate::scheduler::wake_io();
    }
}

enum State {
    Fresh,
    Binding,
    Bound,
    Listening {
        limit: usize,
        pending: VecDeque<Arc<Socket>>,
        cred: PeerCred,
    },
    Connected(Arc<Connection>),
}

pub(crate) struct Socket {
    state: IrqSpinMutex<State>,
}

pub(crate) fn wait<T>(
    nonblocking: bool,
    mut take: impl FnMut() -> FsResult<Option<T>>,
) -> FsResult<T> {
    crate::scheduler::wait_io(|| match take() {
        Ok(Some(value)) => ControlFlow::Break(Ok(value)),
        Err(error) => ControlFlow::Break(Err(error)),
        Ok(None) if nonblocking => ControlFlow::Break(Err(Errno::EAGAIN)),
        Ok(None) if crate::scheduler::signal_pending() => ControlFlow::Break(Err(Errno::EINTR)),
        Ok(None) => ControlFlow::Continue(None),
    })
}

impl Socket {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: IrqSpinMutex::new(State::Fresh),
        })
    }

    pub fn pair(cred: PeerCred) -> [Arc<Self>; 2] {
        let a_to_b = Arc::new(IrqSpinMutex::new(Queue::new()));
        let b_to_a = Arc::new(IrqSpinMutex::new(Queue::new()));
        let first = Arc::new(Self {
            state: IrqSpinMutex::new(State::Connected(Arc::new(Connection {
                incoming: b_to_a.clone(),
                outgoing: a_to_b.clone(),
                peer_cred: cred,
            }))),
        });
        let second = Arc::new(Self {
            state: IrqSpinMutex::new(State::Connected(Arc::new(Connection {
                incoming: a_to_b,
                outgoing: b_to_a,
                peer_cred: cred,
            }))),
        });
        [first, second]
    }

    pub fn peer_cred(&self) -> FsResult<PeerCred> {
        Ok(self.connection()?.peer_cred)
    }

    pub fn bind(&self, link: impl FnOnce() -> FsResult<()>) -> FsResult<()> {
        {
            let mut state = self.state.lock();
            if !matches!(*state, State::Fresh) {
                return Err(Errno::EINVAL);
            }
            *state = State::Binding;
        }
        let result = link();
        *self.state.lock() = if result.is_ok() {
            State::Bound
        } else {
            State::Fresh
        };
        result
    }

    pub fn listen(&self, backlog: usize, cred: PeerCred) -> FsResult<()> {
        let mut state = self.state.lock();
        let limit = backlog.clamp(1, MAX_BACKLOG);
        let grew = match &mut *state {
            State::Bound => {
                *state = State::Listening {
                    limit,
                    pending: VecDeque::with_capacity(MAX_BACKLOG),
                    cred,
                };
                false
            }
            State::Listening { limit: old, .. } => limit > core::mem::replace(old, limit),
            _ => return Err(Errno::EINVAL),
        };
        drop(state);
        if grew {
            crate::scheduler::wake_io();
        }
        Ok(())
    }

    pub fn connect(
        &self,
        listener: Weak<Socket>,
        client_cred: PeerCred,
        nonblocking: bool,
    ) -> FsResult<()> {
        let incoming = Arc::new(IrqSpinMutex::new(Queue::new()));
        let outgoing = Arc::new(IrqSpinMutex::new(Queue::new()));
        let peer = Arc::new(Self {
            state: IrqSpinMutex::new(State::Connected(Arc::new(Connection {
                incoming: outgoing.clone(),
                outgoing: incoming.clone(),
                peer_cred: client_cred,
            }))),
        });
        wait(nonblocking, || {
            let listener = listener.upgrade().ok_or(Errno::ECONNREFUSED)?;
            if core::ptr::eq(self, listener.as_ref()) {
                return Err(Errno::EINVAL);
            }
            let mut own = self.state.lock();
            if !matches!(*own, State::Fresh) {
                return Err(Errno::EISCONN);
            }
            let mut remote = listener.state.lock();
            let State::Listening {
                limit,
                pending,
                cred,
            } = &mut *remote
            else {
                return Err(Errno::ECONNREFUSED);
            };
            if pending.len() >= *limit {
                return Ok(None);
            }
            let connection = Arc::new(Connection {
                incoming: incoming.clone(),
                outgoing: outgoing.clone(),
                peer_cred: *cred,
            });
            pending.push_back(peer.clone());
            *own = State::Connected(connection);
            Ok(Some(()))
        })?;
        crate::scheduler::wake_io();
        Ok(())
    }

    pub fn accept<T>(
        &self,
        nonblocking: bool,
        mut install: impl FnMut(&Arc<Socket>) -> FsResult<T>,
    ) -> FsResult<T> {
        let accepted = wait(nonblocking, || {
            let mut state = self.state.lock();
            let State::Listening { pending, .. } = &mut *state else {
                return Err(Errno::EINVAL);
            };
            let Some(peer) = pending.front() else {
                return Ok(None);
            };
            let value = install(peer)?;
            pending.pop_front();
            Ok(Some(value))
        })?;
        crate::scheduler::wake_io();
        Ok(accepted)
    }

    fn connection(&self) -> FsResult<Arc<Connection>> {
        match &*self.state.lock() {
            State::Connected(connection) => Ok(connection.clone()),
            _ => Err(Errno::ENOTCONN),
        }
    }

    pub fn in_queue_bytes(&self) -> FsResult<i32> {
        let connection = self.connection()?;
        let queue = connection.incoming.lock();
        let bytes: usize = queue.chunks.iter().map(|c| c.bytes.len() - c.offset).sum();
        Ok(bytes.min(i32::MAX as usize) as i32)
    }

    pub fn send(
        &self,
        mut bytes: Vec<u8>,
        rights: Vec<Arc<OpenFile>>,
        nonblocking: bool,
    ) -> FsResult<usize> {
        let connection = self.connection()?;
        if bytes.is_empty() {
            return if rights.is_empty() {
                Ok(0)
            } else {
                Err(Errno::EINVAL)
            };
        }
        bytes.truncate(MAX_MESSAGE);
        let len = bytes.len();
        let mut chunk = Some(Chunk {
            bytes,
            offset: 0,
            rights,
        });
        wait(nonblocking, || {
            let mut queue = connection.outgoing.lock();
            if !queue.reader {
                return Err(Errno::EPIPE);
            }
            if queue.chunks.len() == MAX_CHUNKS {
                return Ok(None);
            }
            queue.chunks.push_back(chunk.take().unwrap());
            Ok(Some(()))
        })?;
        crate::scheduler::wake_io();
        Ok(len)
    }

    pub fn receive(
        &self,
        length: usize,
        nonblocking: bool,
        mut deliver: impl FnMut(&[u8], &[Arc<OpenFile>]) -> FsResult<()>,
    ) -> FsResult<usize> {
        let connection = self.connection()?;
        if length == 0 {
            return Ok(0);
        }
        let (length, rights) = wait(nonblocking, || {
            let mut queue = connection.incoming.lock();
            let writer = queue.writer;
            let Some(chunk) = queue.chunks.front_mut() else {
                return Ok((!writer).then(|| (0, Vec::new())));
            };
            let count = length.min(chunk.bytes.len() - chunk.offset);
            deliver(
                &chunk.bytes[chunk.offset..chunk.offset + count],
                &chunk.rights,
            )?;
            let rights = core::mem::take(&mut chunk.rights);
            chunk.offset += count;
            if chunk.offset == chunk.bytes.len() {
                queue.chunks.pop_front();
            }
            Ok(Some((count, rights)))
        })?;
        drop(rights);
        crate::scheduler::wake_io();
        Ok(length)
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        crate::scheduler::wake_io();
    }
}

impl Inode for Socket {
    fn stat(&self) -> Stat {
        Stat {
            ino: 0,
            fs_id: 0,
            kind: InodeKind::Socket,
            size: 0,
            nlink: 0,
            mtime_ns: 0,
            permissions: Permissions::root(0o600),
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn is_stream(&self) -> bool {
        true
    }
    fn supports_nonblocking(&self) -> bool {
        true
    }
    fn read_stream(&self, buffer: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        self.receive(buffer.len(), nonblocking, |bytes, _| {
            buffer[..bytes.len()].copy_from_slice(bytes);
            Ok(())
        })
    }
    fn write_stream(&self, buffer: &[u8], nonblocking: bool) -> FsResult<usize> {
        self.send(
            buffer[..buffer.len().min(MAX_MESSAGE)].to_vec(),
            Vec::new(),
            nonblocking,
        )
    }
    fn poll_events(&self) -> i16 {
        let state = self.state.lock();
        match &*state {
            State::Listening { pending, .. } => {
                if pending.is_empty() {
                    0
                } else {
                    POLLIN
                }
            }
            State::Connected(connection) => {
                let mut events = 0;
                {
                    let incoming = connection.incoming.lock();
                    if !incoming.chunks.is_empty() || !incoming.writer {
                        events |= POLLIN;
                    }
                    if !incoming.writer {
                        events |= POLLRDHUP;
                    }
                }
                let outgoing = connection.outgoing.lock();
                if !outgoing.reader {
                    events |= POLLHUP;
                } else if outgoing.chunks.len() < MAX_CHUNKS {
                    events |= POLLOUT;
                }
                events
            }
            _ => 0,
        }
    }
}
