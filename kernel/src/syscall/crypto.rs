//! Restricted AF_ALG hash/AEAD subset; no direct userspace pointers enter crypto session code.
use super::{Context, UserMemory, check_range, fd};
use crate::crypto::socket::{Buffer, Parameters, Socket};
use crate::crypto::{Service, global};
use crate::fs::file::OpenFile;
use crate::fs::{Errno, FsResult, OpenFlags};
use alloc::sync::Arc;
const AF_ALG: u64 = 38;
const SEQPACKET: u64 = 5;
const NONBLOCK: u64 = 0x800;
const CLOEXEC: u64 = 0x80000;
const MSG_MORE: u64 = 0x8000;
const DONTWAIT: u64 = 0x40;
const NOSIGNAL: u64 = 0x4000;

pub fn is_socket<M: UserMemory>(ctx: &Context<M>, number: u64) -> bool {
    fd(number)
        .ok()
        .and_then(|fd| ctx.files.get(fd).ok())
        .is_some_and(|file| file.inode.as_any().is::<Socket>())
}
fn get<M: UserMemory>(ctx: &Context<M>, number: u64) -> FsResult<Arc<OpenFile>> {
    let file = ctx.files.get(fd(number)?)?;
    if !file.inode.as_any().is::<Socket>() {
        return Err(Errno::ENOTSOCK);
    }
    Ok(file)
}
fn endpoint(file: &OpenFile) -> &Socket {
    file.inode.as_any().downcast_ref().unwrap()
}
fn flags(options: u64) -> OpenFlags {
    let mut flags = OpenFlags::READ_WRITE;
    if options & CLOEXEC != 0 {
        flags = flags | OpenFlags::CLOEXEC;
    }
    if options & NONBLOCK != 0 {
        flags = flags | OpenFlags::NONBLOCK;
    }
    flags
}
fn install<M: UserMemory>(ctx: &Context<M>, socket: Arc<Socket>, options: u64) -> FsResult<u64> {
    let limit = socket.service.session_limit();
    let file = OpenFile::try_new(socket, flags(options))?;
    ctx.files
        .insert_limited(file, limit, |inode| inode.as_any().is::<Socket>())
        .map(u64::from)
}
pub fn socket<M: UserMemory>(ctx: &Context<M>, kind: u64, protocol: u64) -> FsResult<u64> {
    socket_with_service(ctx, kind, protocol, global())
}
pub fn socket_with_service<M: UserMemory>(
    ctx: &Context<M>,
    kind: u64,
    protocol: u64,
    service: Arc<Service>,
) -> FsResult<u64> {
    if kind & !(CLOEXEC | NONBLOCK) != SEQPACKET || protocol != 0 {
        return Err(Errno::EPROTONOSUPPORT);
    }
    install(ctx, Socket::new(service)?, kind)
}
fn name(bytes: &[u8]) -> FsResult<&str> {
    let end = bytes.iter().position(|b| *b == 0).ok_or(Errno::EINVAL)?;
    core::str::from_utf8(&bytes[..end]).map_err(|_| Errno::EINVAL)
}
pub fn bind<M: UserMemory>(ctx: &Context<M>, number: u64, address: u64, len: u64) -> FsResult<u64> {
    let file = get(ctx, number)?;
    if len != 88 {
        return Err(Errno::EINVAL);
    }
    let mut bytes = [0; 88];
    ctx.memory.read(address, &mut bytes)?;
    if u16::from_le_bytes(bytes[..2].try_into().unwrap()) as u64 != AF_ALG {
        return Err(Errno::EAFNOSUPPORT);
    }
    if bytes[16..24] != [0; 8] {
        return Err(Errno::EOPNOTSUPP);
    }
    endpoint(&file).bind(name(&bytes[2..16])?, name(&bytes[24..88])?)?;
    Ok(0)
}
pub fn setsockopt<M: UserMemory>(
    ctx: &Context<M>,
    [number, level, option, value, len, _]: [u64; 6],
) -> FsResult<u64> {
    let file = get(ctx, number)?;
    let socket = endpoint(&file);
    if level != 279 {
        return Err(Errno::EOPNOTSUPP);
    }
    // Linux passes authsize in optlen, not through optval.
    if option == 5 {
        socket.set_authsize(usize::try_from(len).map_err(|_| Errno::EINVAL)?)?;
        return Ok(0);
    }
    if option != 1 {
        return Err(Errno::EOPNOTSUPP);
    }
    if len > 4096 {
        return Err(Errno::E2BIG);
    }
    let mut key = Buffer::new(&socket.service, len as usize)?;
    if len != 0 {
        ctx.memory.read(value, &mut key.bytes)?;
    }
    socket.set_key(&key.bytes)?;
    Ok(0)
}
pub fn accept<M: UserMemory>(
    ctx: &Context<M>,
    number: u64,
    address: u64,
    len: u64,
    options: u64,
) -> FsResult<u64> {
    let file = get(ctx, number)?;
    if options & !(CLOEXEC | NONBLOCK) != 0 {
        return Err(Errno::EINVAL);
    }
    // AF_ALG accepts don't return peer addresses. The supported subset uses NULL.
    if address != 0 || len != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    endpoint(&file).accept(|child| install(ctx, child, options))
}
struct Message {
    iov: [(u64, usize); 16],
    iov_count: usize,
    capacity: usize,
    control: u64,
    control_len: usize,
}
fn word(record: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(record[offset..offset + 8].try_into().unwrap())
}
impl Message {
    fn read<M: UserMemory>(ctx: &Context<M>, header: u64) -> FsResult<Self> {
        let mut record = [0; 56];
        ctx.memory.read(header, &mut record)?;
        if word(&record, 0) != 0 || u32::from_le_bytes(record[8..12].try_into().unwrap()) != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        let count = word(&record, 24);
        if count > 16 {
            return Err(Errno::EMSGSIZE);
        }
        if word(&record, 40) > 256 {
            return Err(Errno::EMSGSIZE);
        }
        let mut iov = [(0, 0); 16];
        let mut capacity = 0usize;
        for index in 0..count {
            let pointer = word(&record, 16)
                .checked_add(index * 16)
                .ok_or(Errno::EFAULT)?;
            let mut pair = [0; 16];
            ctx.memory.read(pointer, &mut pair)?;
            let len = usize::try_from(word(&pair, 8)).map_err(|_| Errno::EMSGSIZE)?;
            capacity = capacity.checked_add(len).ok_or(Errno::EMSGSIZE)?;
            let address = word(&pair, 0);
            check_range(address, len)?;
            iov[index as usize] = (address, len);
        }
        Ok(Self {
            iov,
            iov_count: count as usize,
            capacity,
            control: word(&record, 32),
            control_len: word(&record, 40) as usize,
        })
    }
}
/// Parse one bounded x86-64 ancillary record set; reject duplicates/missing fields.
fn parameters<M: UserMemory>(ctx: &Context<M>, message: &Message) -> FsResult<Parameters> {
    let mut control = [0u8; 256];
    ctx.memory
        .read(message.control, &mut control[..message.control_len])?;
    parse_parameters(&control[..message.control_len])
}
pub(crate) fn parse_parameters(control: &[u8]) -> FsResult<Parameters> {
    if control.len() > 256 {
        return Err(Errno::EMSGSIZE);
    }
    let (mut operation, mut nonce, mut assoc) = (None, None, None);
    let mut offset = 0usize;
    while offset < control.len() {
        let remaining = &control[offset..];
        if remaining.len() < 16 {
            return Err(Errno::EINVAL);
        }
        let len = usize::try_from(word(remaining, 0)).map_err(|_| Errno::EINVAL)?;
        if len < 16 || len > remaining.len() {
            return Err(Errno::EINVAL);
        }
        let level = u32::from_le_bytes(remaining[8..12].try_into().unwrap());
        let kind = u32::from_le_bytes(remaining[12..16].try_into().unwrap());
        if level != 279 {
            return Err(Errno::EOPNOTSUPP);
        }
        let data = &remaining[16..len];
        match kind {
            3 => {
                if operation.is_some() || data.len() != 4 {
                    return Err(Errno::EINVAL);
                }
                operation = Some(match u32::from_le_bytes(data.try_into().unwrap()) {
                    0 => false,
                    1 => true,
                    _ => return Err(Errno::EINVAL),
                });
            }
            2 => {
                if nonce.is_some()
                    || data.len() != 16
                    || u32::from_le_bytes(data[..4].try_into().unwrap()) != 12
                {
                    return Err(Errno::EINVAL);
                }
                nonce = Some(data[4..].try_into().unwrap());
            }
            4 => {
                if assoc.is_some() || data.len() != 4 {
                    return Err(Errno::EINVAL);
                }
                assoc = Some(u32::from_le_bytes(data.try_into().unwrap()) as usize);
            }
            _ => return Err(Errno::EOPNOTSUPP),
        }
        let next = len.checked_add(7).ok_or(Errno::EINVAL)? & !7;
        if next >= remaining.len() {
            break;
        }
        offset = offset.checked_add(next).ok_or(Errno::EINVAL)?;
    }
    Ok(Parameters {
        nonce: nonce.ok_or(Errno::EINVAL)?,
        assoc: assoc.ok_or(Errno::EINVAL)?,
        encrypt: operation.ok_or(Errno::EINVAL)?,
    })
}
pub fn sendmsg<M: UserMemory>(
    ctx: &Context<M>,
    number: u64,
    header: u64,
    options: u64,
) -> FsResult<u64> {
    if options & !(MSG_MORE | DONTWAIT | NOSIGNAL) != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    let file = get(ctx, number)?;
    let socket = endpoint(&file);
    let message = Message::read(ctx, header)?;
    if message.capacity > socket.service.request_limit() {
        return Err(Errno::EMSGSIZE);
    }
    let aead = socket.is_aead();
    let params = if aead {
        if options & MSG_MORE != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        Some(parameters(ctx, &message)?)
    } else {
        if message.control_len != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        None
    };
    let mut input = Buffer::new(&socket.service, message.capacity)?;
    let mut used = 0;
    for (address, len) in message.iov[..message.iov_count].iter().copied() {
        if len != 0 {
            ctx.memory
                .read(address, &mut input.bytes[used..used + len])?;
        }
        used += len;
    }
    if let Some(params) = params {
        socket.send_aead(params, input).map(|n| n as u64)
    } else {
        socket
            .send(&input.bytes, options & MSG_MORE != 0)
            .map(|n| n as u64)
    }
}
pub fn recvmsg<M: UserMemory>(
    ctx: &Context<M>,
    number: u64,
    header: u64,
    options: u64,
) -> FsResult<u64> {
    if options & !DONTWAIT != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    let file = get(ctx, number)?;
    let socket = endpoint(&file);
    let message = Message::read(ctx, header)?;
    if message.control_len != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    let aead = socket.is_aead();
    let deliver = |digest: &[u8]| {
        let count = digest.len().min(message.capacity);
        let mut remaining = &digest[..count];
        for (address, len) in message.iov[..message.iov_count].iter().copied() {
            let n = len.min(remaining.len());
            if n != 0 {
                ctx.memory.write(address, &remaining[..n])?;
            }
            remaining = &remaining[n..];
        }
        ctx.memory.write(
            header.checked_add(40).ok_or(Errno::EFAULT)?,
            &0u64.to_le_bytes(),
        )?;
        let flags = if count < digest.len() { 0x20u32 } else { 0 };
        ctx.memory.write(
            header.checked_add(48).ok_or(Errno::EFAULT)?,
            &flags.to_le_bytes(),
        )?;
        Ok(count as u64)
    };
    if aead {
        socket.receive_aead(message.capacity, deliver)
    } else {
        socket.receive(deliver)
    }
}
pub fn read<M: UserMemory>(ctx: &Context<M>, number: u64, address: u64, len: u64) -> FsResult<u64> {
    let file = get(ctx, number)?;
    let len = usize::try_from(len).map_err(|_| Errno::EINVAL)?;
    let socket = endpoint(&file);
    let deliver = |digest: &[u8]| {
        let n = len.min(digest.len());
        if n != 0 {
            ctx.memory.write(address, &digest[..n])?;
        }
        Ok(n as u64)
    };
    if socket.is_aead() {
        socket.receive_aead(len, deliver)
    } else {
        socket.receive(deliver)
    }
}
pub fn write<M: UserMemory>(
    ctx: &Context<M>,
    number: u64,
    address: u64,
    len: u64,
) -> FsResult<u64> {
    let file = get(ctx, number)?;
    let socket = endpoint(&file);
    if len > socket.service.request_limit() as u64 {
        return Err(Errno::EMSGSIZE);
    }
    let mut input = Buffer::new(&socket.service, len as usize)?;
    if len != 0 {
        ctx.memory.read(address, &mut input.bytes)?;
    }
    socket.send(&input.bytes, false).map(|n| n as u64)
}
