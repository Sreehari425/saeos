use super::{Context, UserMemory, fd};
use crate::fs::file::OpenFile;
use crate::fs::{Errno, FsResult, OpenFlags};
use crate::net::socket::{Kind, Socket};
use crate::net::tcp::Socket as Stream;
use crate::net::wire::unicast;
use crate::net::with_tcp;
use alloc::sync::Arc;
use core::any::Any;
use core::net::{Ipv4Addr, SocketAddrV4};

const AF_INET: u64 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_CLOEXEC: u64 = super::abi::O_CLOEXEC;
const SOCK_NONBLOCK: u64 = 0x800;
const MSG_DONTWAIT: u64 = 0x40;
const SOCKADDR_SIZE: usize = 16;

fn get<M: UserMemory>(ctx: &Context<'_, M>, number: u64) -> FsResult<Arc<Socket>> {
    let file = ctx.files.get(fd(number)?)?;
    let inode: Arc<dyn Any + Send + Sync> = file.inode.clone();
    inode.downcast().map_err(|inode| {
        if inode.is::<Stream>() {
            Errno::EOPNOTSUPP
        } else {
            Errno::ENOTSOCK
        }
    })
}

fn address<M: UserMemory>(ctx: &Context<'_, M>, pointer: u64, size: u64) -> FsResult<SocketAddrV4> {
    if size < SOCKADDR_SIZE as u64 {
        return Err(Errno::EINVAL);
    }
    let mut bytes = [0; SOCKADDR_SIZE];
    ctx.memory.read(pointer, &mut bytes)?;
    if u64::from(u16::from_le_bytes([bytes[0], bytes[1]])) != AF_INET {
        return Err(Errno::EAFNOSUPPORT);
    }
    Ok(SocketAddrV4::new(
        Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]),
        u16::from_be_bytes([bytes[2], bytes[3]]),
    ))
}

pub fn socket<M: UserMemory>(
    ctx: &Context<'_, M>,
    family: u64,
    ty: u64,
    protocol: u64,
) -> FsResult<u64> {
    if family != AF_INET {
        return Err(Errno::EAFNOSUPPORT);
    }
    let mut open_flags = OpenFlags::READ_WRITE;
    if ty & SOCK_NONBLOCK != 0 || ty & 0xf == SOCK_DGRAM {
        open_flags = open_flags | OpenFlags::NONBLOCK;
    }
    if ty & SOCK_CLOEXEC != 0 {
        open_flags = open_flags | OpenFlags::CLOEXEC;
    }
    match ty & !(SOCK_NONBLOCK | SOCK_CLOEXEC) {
        SOCK_STREAM => {
            if !matches!(protocol, 0 | 6) {
                return Err(Errno::EPROTONOSUPPORT);
            }
            let stream = with_tcp(|tcp, _, _| tcp.open())?;
            return ctx
                .files
                .insert(OpenFile::new(stream, open_flags))
                .map(u64::from);
        }
        SOCK_DGRAM => {}
        _ => return Err(Errno::EOPNOTSUPP),
    }
    let kind = match protocol {
        0 | 17 => Kind::Udp,
        1 => Kind::Echo,
        _ => return Err(Errno::EPROTONOSUPPORT),
    };
    let socket = crate::net::open(kind)?;
    ctx.files
        .insert(OpenFile::new(socket, open_flags))
        .map(u64::from)
}

pub fn bind<M: UserMemory>(
    ctx: &Context<'_, M>,
    number: u64,
    pointer: u64,
    size: u64,
) -> FsResult<u64> {
    let inode = ctx.files.get(fd(number)?)?.inode.clone();
    if let Some(stream) = inode.as_any().downcast_ref::<Stream>() {
        let addr = address(ctx, pointer, size)?;
        with_tcp(|tcp, config, _| {
            let local = config.map_or(Ipv4Addr::UNSPECIFIED, |config| config.ip);
            tcp.bind(stream, addr, local, crate::random::word)
        })?;
    } else {
        let inode: Arc<dyn Any + Send + Sync> = inode;
        let socket = inode.downcast::<Socket>().map_err(|_| Errno::ENOTSOCK)?;
        crate::net::bind(&socket, address(ctx, pointer, size)?)?;
    }
    Ok(0)
}

pub fn sendto<M: UserMemory>(
    ctx: &Context<'_, M>,
    [number, buf, len, flags, addr, size]: [u64; 6],
) -> FsResult<u64> {
    if flags & !MSG_DONTWAIT != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    if len > (crate::net::wire::MTU - 20) as u64 {
        return Err(Errno::EMSGSIZE);
    }
    let socket = get(ctx, number)?;
    let addr = address(ctx, addr, size)?;
    let mut bytes = alloc::vec![0; len as usize];
    if len != 0 {
        ctx.memory.read(buf, &mut bytes)?;
    }
    crate::net::send(&socket, addr, &bytes)?;
    Ok(len)
}

pub fn recvfrom<M: UserMemory>(
    ctx: &Context<'_, M>,
    [number, buf, len, flags, addr, size]: [u64; 6],
) -> FsResult<u64> {
    if flags & !MSG_DONTWAIT != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    get(ctx, number)?.receive(|source, bytes| {
        let copied = (len.min(bytes.len() as u64)) as usize;
        if addr != 0 {
            copy_address(ctx, source, addr, size)?;
        }
        if copied != 0 {
            ctx.memory.write(buf, &bytes[..copied])?;
        }
        Ok(copied as u64)
    })
}

fn stream<M: UserMemory>(ctx: &Context<'_, M>, number: u64) -> FsResult<Arc<Stream>> {
    let file = ctx.files.get(fd(number)?)?;
    let is_socket = file.inode.kind() == crate::fs::inode::InodeKind::Socket;
    let inode: Arc<dyn Any + Send + Sync> = file.inode.clone();
    inode.downcast().map_err(|_| {
        if is_socket {
            Errno::EOPNOTSUPP
        } else {
            Errno::ENOTSOCK
        }
    })
}

fn copy_address<M: UserMemory>(
    ctx: &Context<'_, M>,
    source: SocketAddrV4,
    addr: u64,
    size: u64,
) -> FsResult<()> {
    let mut size_bytes = [0; 4];
    ctx.memory.read(size, &mut size_bytes)?;
    let capacity = u32::from_le_bytes(size_bytes) as usize;
    let mut sockaddr = [0; SOCKADDR_SIZE];
    sockaddr[..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    sockaddr[2..4].copy_from_slice(&source.port().to_be_bytes());
    sockaddr[4..8].copy_from_slice(&source.ip().octets());
    if capacity != 0 {
        ctx.memory
            .write(addr, &sockaddr[..capacity.min(SOCKADDR_SIZE)])?;
    }
    ctx.memory
        .write(size, &(SOCKADDR_SIZE as u32).to_le_bytes())
}

pub fn connect<M: UserMemory>(
    ctx: &Context<'_, M>,
    number: u64,
    pointer: u64,
    size: u64,
) -> FsResult<u64> {
    let socket = stream(ctx, number)?;
    let remote = address(ctx, pointer, size)?;
    let nonblock = ctx
        .files
        .get(fd(number)?)?
        .status_flags()
        .contains(OpenFlags::NONBLOCK);
    let mut first = true;
    wait(nonblock, || {
        let result = with_tcp(|tcp, config, now| {
            let config = config.ok_or(Errno::EADDRNOTAVAIL)?;
            if !unicast(*remote.ip()) || config.directed_broadcast(*remote.ip()) {
                return Err(Errno::EADDRNOTAVAIL);
            }
            if config.next_hop(*remote.ip()).is_none() {
                return Err(Errno::ENETUNREACH);
            }
            tcp.connect(&socket, remote, config.ip, now, crate::random::word)
        });
        let result = match result {
            Err(Errno::EISCONN) if !first && !nonblock => Ok(0),
            Err(Errno::EINPROGRESS | Errno::EALREADY) if !nonblock => Err(Errno::EAGAIN),
            other => other.map(|()| 0),
        };
        first = false;
        result
    })
}

pub fn listen<M: UserMemory>(ctx: &Context<'_, M>, number: u64, backlog: u64) -> FsResult<u64> {
    let socket = stream(ctx, number)?;
    crate::random::ready()?;
    with_tcp(|tcp, _, _| tcp.listen(&socket, (backlog as i32).max(0) as usize))?;
    Ok(0)
}

pub fn accept<M: UserMemory>(
    ctx: &Context<'_, M>,
    number: u64,
    addr: u64,
    size: u64,
    flags: u64,
) -> FsResult<u64> {
    if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let socket = stream(ctx, number)?;
    let mut open_flags = OpenFlags::READ_WRITE;
    if flags & SOCK_NONBLOCK != 0 {
        open_flags = open_flags | OpenFlags::NONBLOCK;
    }
    if flags & SOCK_CLOEXEC != 0 {
        open_flags = open_flags | OpenFlags::CLOEXEC;
    }
    wait(
        ctx.files
            .get(fd(number)?)?
            .status_flags()
            .contains(OpenFlags::NONBLOCK),
        || {
            with_tcp(|tcp, _, _| {
                tcp.accept(&socket, |child, peer| {
                    if addr != 0 {
                        copy_address(ctx, peer, addr, size)?;
                    }
                    ctx.files
                        .insert(OpenFile::new(child, open_flags))
                        .map(u64::from)
                })
            })
        },
    )
}

pub fn shutdown<M: UserMemory>(ctx: &Context<'_, M>, number: u64, how: u64) -> FsResult<u64> {
    let socket = stream(ctx, number)?;
    if how != 1 {
        return Err(Errno::EOPNOTSUPP);
    }
    with_tcp(|tcp, _, _| tcp.shutdown(&socket))?;
    Ok(0)
}

pub fn read_stream<M: UserMemory>(
    ctx: &Context<'_, M>,
    fd: u32,
    buffer: u64,
    limit: usize,
) -> FsResult<Option<u64>> {
    let file = ctx.files.get(fd)?;
    let Some(socket) = file.inode.as_any().downcast_ref::<Stream>() else {
        return Ok(None);
    };
    if !file.flags.contains(OpenFlags::READ) {
        return Err(Errno::EBADF);
    }
    wait(file.status_flags().contains(OpenFlags::NONBLOCK), || {
        with_tcp(|tcp, _, _| {
            tcp.read(socket, limit, |data| {
                if !data.is_empty() {
                    ctx.memory.write(buffer, data)?;
                }
                Ok(Some(data.len() as u64))
            })
        })
    })
}

fn wait<T>(nonblock: bool, mut operation: impl FnMut() -> FsResult<T>) -> FsResult<T> {
    if nonblock {
        return operation();
    }
    crate::scheduler::wait_io(|| match operation() {
        Err(Errno::EAGAIN) if crate::scheduler::signal_pending() => {
            core::ops::ControlFlow::Break(Err(Errno::EINTR))
        }
        Err(Errno::EAGAIN) => core::ops::ControlFlow::Continue(None),
        result => core::ops::ControlFlow::Break(result),
    })
}
pub fn write_stream<M: UserMemory>(
    ctx: &Context<'_, M>,
    number: u32,
    bytes: &[u8],
) -> FsResult<Option<u64>> {
    let file = ctx.files.get(number)?;
    let Some(socket) = file.inode.as_any().downcast_ref::<Stream>() else {
        return Ok(None);
    };
    if !file.flags.contains(OpenFlags::WRITE) {
        return Err(Errno::EBADF);
    }
    wait(file.status_flags().contains(OpenFlags::NONBLOCK), || {
        with_tcp(|tcp, _, _| tcp.write(socket, bytes).map(|n| Some(n as u64)))
    })
}
pub fn name<M: UserMemory>(
    ctx: &Context<'_, M>,
    number: u64,
    addr: u64,
    len: u64,
    peer: bool,
) -> FsResult<u64> {
    let socket = stream(ctx, number)?;
    let (local, remote) = with_tcp(|tcp, _, _| tcp.endpoints(&socket))?;
    copy_address(
        ctx,
        if peer {
            remote.ok_or(Errno::ENOTCONN)?
        } else {
            local
        },
        addr,
        len,
    )?;
    Ok(0)
}
pub fn sockopt<M: UserMemory>(
    ctx: &Context<'_, M>,
    [number, level, option, value, len, _]: [u64; 6],
    get: bool,
) -> FsResult<u64> {
    let socket = stream(ctx, number)?;
    if get {
        let mut size = [0; 4];
        ctx.memory.read(len, &mut size)?;
        if u32::from_le_bytes(size) < 4 {
            return Err(Errno::EINVAL);
        }
        let result = with_tcp(|tcp, _, _| {
            Ok(match (level, option) {
                (1, 3) => 1,
                (1, 4) => tcp.socket_error(&socket),
                (1, 2) => tcp.reuseaddr(&socket, None) as i32,
                (6, 1) => 1,
                _ => return Err(Errno::EOPNOTSUPP),
            })
        })?;
        ctx.memory.write(value, &result.to_le_bytes())?;
        ctx.memory.write(len, &4u32.to_le_bytes())?;
    } else {
        if len != 4 {
            return Err(Errno::EINVAL);
        }
        let mut bytes = [0; 4];
        ctx.memory.read(value, &mut bytes)?;
        let v = i32::from_le_bytes(bytes);
        with_tcp(|tcp, _, _| match (level, option) {
            (1, 2) => {
                tcp.reuseaddr(&socket, Some(v != 0));
                Ok(())
            }
            (6, 1) if v != 0 => Ok(()),
            _ => Err(Errno::EOPNOTSUPP),
        })?;
    }
    Ok(0)
}
