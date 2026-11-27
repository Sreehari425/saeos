use super::{Context, UserMemory, fd};
use crate::fs::file::OpenFile;
use crate::fs::{Errno, FsResult, OpenFlags};
use crate::net::socket::{Kind, Socket};
use alloc::sync::Arc;
use core::any::Any;
use core::net::{Ipv4Addr, SocketAddrV4};

const AF_INET: u64 = 2;
const SOCK_DGRAM: u64 = 2;
const SOCK_NONBLOCK: u64 = 0x800;
const MSG_DONTWAIT: u64 = 0x40;
const SOCKADDR_SIZE: usize = 16;

fn get<M: UserMemory>(ctx: &Context<'_, M>, number: u64) -> FsResult<Arc<Socket>> {
    let file = ctx.files.get(fd(number)?)?;
    let inode: Arc<dyn Any + Send + Sync> = file.inode.clone();
    inode.downcast().map_err(|_| Errno::ENOTSOCK)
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
    if ty != (SOCK_DGRAM | SOCK_NONBLOCK) {
        return Err(Errno::EOPNOTSUPP);
    }
    let kind = match protocol {
        0 | 17 => Kind::Udp,
        1 => Kind::Echo,
        _ => return Err(Errno::EPROTONOSUPPORT),
    };
    let socket = crate::net::open(kind)?;
    ctx.files
        .insert(OpenFile::new(socket, OpenFlags::READ_WRITE))
        .map(u64::from)
}

pub fn bind<M: UserMemory>(
    ctx: &Context<'_, M>,
    number: u64,
    pointer: u64,
    size: u64,
) -> FsResult<u64> {
    crate::net::bind(&get(ctx, number)?, address(ctx, pointer, size)?)?;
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
                .write(size, &(SOCKADDR_SIZE as u32).to_le_bytes())?;
        }
        if copied != 0 {
            ctx.memory.write(buf, &bytes[..copied])?;
        }
        Ok(copied as u64)
    })
}
