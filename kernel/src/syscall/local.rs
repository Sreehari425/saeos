//! Native local IPC using the x86-64 UNIX socket and ancillary-data layouts.
use super::{Context, UserMemory, fd};
use crate::fs::credentials::Permissions;
use crate::fs::file::OpenFile;
use crate::fs::inode::{DeviceMapping, InodeKind};
use crate::fs::local::{MAX_MESSAGE, Socket};
use crate::fs::{Errno, FsResult, Inode, OpenFlags, Stat};
use crate::mm::dma::{DmaBuffer, DmaConstraints};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicUsize, Ordering};

const UNIX: u64 = 1;
const NONBLOCK: u64 = 0x800;
const CLOEXEC: u64 = 0x80000;
const DONTWAIT: u64 = 0x40;
const NOSIGNAL: u64 = 0x4000;
const CMSG_CLOEXEC: u64 = 0x4000_0000;
const CONTROL_TRUNCATED: u32 = 8;

fn flags(flags: u64) -> OpenFlags {
    let mut open = OpenFlags::READ_WRITE;
    if flags & NONBLOCK != 0 {
        open = open | OpenFlags::NONBLOCK;
    }
    if flags & CLOEXEC != 0 {
        open = open | OpenFlags::CLOEXEC;
    }
    open
}

fn socket_file<M: UserMemory>(ctx: &Context<M>, number: u64) -> FsResult<Arc<OpenFile>> {
    let file = ctx.files.get(fd(number)?)?;
    if !file.inode.as_any().is::<Socket>() {
        return Err(Errno::ENOTSOCK);
    }
    Ok(file)
}

pub fn is_socket<M: UserMemory>(ctx: &Context<M>, number: u64) -> bool {
    socket_file(ctx, number).is_ok()
}

pub fn socket<M: UserMemory>(ctx: &Context<M>, kind: u64, protocol: u64) -> FsResult<u64> {
    if kind & !(NONBLOCK | CLOEXEC) != 1 || protocol != 0 {
        return Err(Errno::EPROTONOSUPPORT);
    }
    ctx.files
        .insert(OpenFile::new(Socket::new(), flags(kind)))
        .map(u64::from)
}

fn path<M: UserMemory>(ctx: &Context<M>, address: u64, size: u64) -> FsResult<String> {
    if !(3..=110).contains(&size) {
        return Err(Errno::EINVAL);
    }
    let mut bytes = [0; 110];
    let bytes = &mut bytes[..size as usize];
    ctx.memory.read(address, bytes)?;
    if u16::from_le_bytes([bytes[0], bytes[1]]) != UNIX as u16 {
        return Err(Errno::EAFNOSUPPORT);
    }
    let name = &bytes[2..];
    let end = name
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(name.len());
    if end == 0 {
        return Err(Errno::EINVAL);
    }
    let name = core::str::from_utf8(&name[..end]).map_err(|_| Errno::EINVAL)?;
    Ok(crate::fs::path::resolve(&ctx.process.cwd(), name))
}

pub fn bind<M: UserMemory>(
    ctx: &Context<M>,
    number: u64,
    address: u64,
    size: u64,
) -> FsResult<u64> {
    let file = socket_file(ctx, number)?;
    let inode: Arc<dyn Any + Send + Sync> = file.inode.clone();
    let socket = inode.downcast::<Socket>().map_err(|_| Errno::ENOTSOCK)?;
    let path = path(ctx, address, size)?;
    socket.bind(|| {
        ctx.vfs
            .bind_socket(&path, &socket, &ctx.process.credentials())
    })?;
    Ok(0)
}

pub fn connect<M: UserMemory>(
    ctx: &Context<M>,
    number: u64,
    address: u64,
    size: u64,
) -> FsResult<u64> {
    let file = socket_file(ctx, number)?;
    let socket = file.inode.as_any().downcast_ref::<Socket>().unwrap();
    let path = path(ctx, address, size)?;
    let listener = ctx.vfs.socket_address(&path, &ctx.process.credentials())?;
    socket.connect(listener, file.nonblocking())?;
    Ok(0)
}

pub fn listen<M: UserMemory>(ctx: &Context<M>, number: u64, backlog: u64) -> FsResult<u64> {
    let file = socket_file(ctx, number)?;
    file.inode
        .as_any()
        .downcast_ref::<Socket>()
        .unwrap()
        .listen(backlog as usize)?;
    Ok(0)
}

pub fn accept<M: UserMemory>(
    ctx: &Context<M>,
    number: u64,
    address: u64,
    size: u64,
    options: u64,
) -> FsResult<u64> {
    if options & !(NONBLOCK | CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    if address != 0 {
        let mut capacity = [0; 4];
        ctx.memory.read(size, &mut capacity)?;
        if u32::from_le_bytes(capacity) >= 2 {
            ctx.memory.write(address, &(UNIX as u16).to_le_bytes())?;
        }
        ctx.memory.write(size, &2u32.to_le_bytes())?;
    }
    let file = socket_file(ctx, number)?;
    let socket = file.inode.as_any().downcast_ref::<Socket>().unwrap();
    socket.accept(file.nonblocking(), |peer| {
        ctx.files
            .insert(OpenFile::new(peer.clone(), flags(options)))
            .map(u64::from)
    })
}

struct Message {
    iov: Vec<(u64, usize)>,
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
        if word(&record, 0) != 0 || word(&record, 24) > 16 {
            return Err(Errno::EINVAL);
        }
        let mut iov = Vec::new();
        let mut capacity = 0;
        for index in 0..word(&record, 24) {
            let mut entry = [0; 16];
            let address = word(&record, 16)
                .checked_add(index * 16)
                .ok_or(Errno::EFAULT)?;
            ctx.memory.read(address, &mut entry)?;
            let length = (word(&entry, 8) as usize).min(MAX_MESSAGE - capacity);
            iov.push((word(&entry, 0), length));
            capacity += length;
        }
        Ok(Self {
            iov,
            capacity,
            control: word(&record, 32),
            control_len: word(&record, 40) as usize,
        })
    }
}

pub fn sendmsg<M: UserMemory>(
    ctx: &Context<M>,
    number: u64,
    header: u64,
    flags: u64,
) -> FsResult<u64> {
    if flags & !(DONTWAIT | NOSIGNAL) != 0 {
        return Err(Errno::EINVAL);
    }
    let file = socket_file(ctx, number)?;
    let message = Message::read(ctx, header)?;
    let mut bytes = alloc::vec![0; message.capacity];
    let mut offset = 0;
    for (address, length) in message.iov {
        if length != 0 {
            ctx.memory
                .read(address, &mut bytes[offset..offset + length])?;
        }
        offset += length;
    }
    let mut rights = Vec::new();
    if message.control_len != 0 {
        if !(20..=32).contains(&message.control_len) {
            return Err(Errno::EINVAL);
        }
        let mut control = [0; 32];
        ctx.memory
            .read(message.control, &mut control[..message.control_len])?;
        let size = word(&control, 0) as usize;
        if !(20..=message.control_len).contains(&size)
            || !(size - 16).is_multiple_of(4)
            || control[8..16] != [1, 0, 0, 0, 1, 0, 0, 0]
            || message.control_len > size.next_multiple_of(8)
        {
            return Err(Errno::EINVAL);
        }
        for fd in control[16..size].as_chunks::<4>().0 {
            let right = ctx.files.get(u32::from_le_bytes(*fd))?;
            // Exclude socket cycles and borrowed device session capabilities.
            if !matches!(
                right.inode.kind(),
                InodeKind::File | InodeKind::Directory | InodeKind::Pipe
            ) {
                return Err(Errno::EOPNOTSUPP);
            }
            rights.push(right);
        }
    }
    let socket = file.inode.as_any().downcast_ref::<Socket>().unwrap();
    socket
        .send(bytes, rights, file.nonblocking() || flags & DONTWAIT != 0)
        .map(|n| n as u64)
}

pub fn recvmsg<M: UserMemory>(
    ctx: &Context<M>,
    number: u64,
    header: u64,
    flags: u64,
) -> FsResult<u64> {
    if flags & !(DONTWAIT | CMSG_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let file = socket_file(ctx, number)?;
    let message = Message::read(ctx, header)?;
    let socket = file.inode.as_any().downcast_ref::<Socket>().unwrap();
    let count = socket.receive(
        message.capacity,
        file.nonblocking() || flags & DONTWAIT != 0,
        |mut bytes, rights| {
            for &(address, capacity) in &message.iov {
                let count = capacity.min(bytes.len());
                if count != 0 {
                    ctx.memory.write(address, &bytes[..count])?;
                    bytes = &bytes[count..];
                }
            }
            let fitting = rights.len().min(message.control_len.saturating_sub(16) / 4);
            ctx.files.receive_descriptors(
                &rights[..fitting],
                flags & CMSG_CLOEXEC != 0,
                |numbers| {
                    let mut used = 0;
                    if !numbers.is_empty() {
                        let mut control = [0; 32];
                        let size = 16 + numbers.len() * 4;
                        used = size.next_multiple_of(8).min(message.control_len);
                        control[..8].copy_from_slice(&(size as u64).to_le_bytes());
                        control[8..16].copy_from_slice(&[1, 0, 0, 0, 1, 0, 0, 0]);
                        for (number, out) in
                            numbers.iter().zip(control[16..].as_chunks_mut::<4>().0)
                        {
                            *out = number.to_le_bytes();
                        }
                        ctx.memory.write(message.control, &control[..used])?;
                    }
                    ctx.memory
                        .write(header + 40, &(used as u64).to_le_bytes())?;
                    let result = if fitting < rights.len() {
                        CONTROL_TRUNCATED
                    } else {
                        0
                    };
                    ctx.memory.write(header + 48, &result.to_le_bytes())
                },
            )
        },
    )?;
    if count == 0 {
        ctx.memory.write(header + 40, &0u64.to_le_bytes())?;
        ctx.memory.write(header + 48, &0u32.to_le_bytes())?;
    }
    Ok(count as u64)
}

const SHM_BUDGET: usize = 128 * 1024 * 1024;
const SHM_MAX: usize = 32 * 1024 * 1024;
static CHARGED: AtomicUsize = AtomicUsize::new(0);

struct Charge(usize);

impl Drop for Charge {
    fn drop(&mut self) {
        CHARGED.fetch_sub(self.0, Ordering::Release);
    }
}

struct Backing {
    data: DmaBuffer,
    _charge: Charge,
}

struct SharedMemory {
    backing: Arc<Backing>,
    length: usize,
    permissions: Permissions,
}

impl Inode for SharedMemory {
    fn stat(&self) -> Stat {
        Stat {
            ino: 0,
            fs_id: 0,
            kind: InodeKind::File,
            size: self.length as u64,
            nlink: 0,
            mtime_ns: 0,
            permissions: self.permissions,
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn mmap(&self, offset: u64, length: u64) -> FsResult<DeviceMapping> {
        const PAGE: usize = 4096;
        let end = offset.checked_add(length).ok_or(Errno::EINVAL)?;
        if end > self.length.next_multiple_of(PAGE) as u64 {
            return Err(Errno::EINVAL);
        }
        let first = offset as usize / PAGE;
        let count = (length as usize).div_ceil(PAGE);
        let frames = self.backing.data.scattered_frames().ok_or(Errno::EIO)?;
        Ok(DeviceMapping {
            physical: 0,
            frames: Some(
                frames[first..first + count]
                    .iter()
                    .map(|frame| frame.0)
                    .collect(),
            ),
            write_combining: false,
            uncacheable: false,
            dontfork: false,
            owner: Some(self.backing.clone()),
        })
    }
}

pub fn shm_create<M: UserMemory>(ctx: &Context<M>, length: u64, options: u64) -> FsResult<u64> {
    if !(1..=SHM_MAX as u64).contains(&length) || options & !CLOEXEC != 0 {
        return Err(Errno::EINVAL);
    }
    let length = length as usize;
    let charge = length.next_multiple_of(4096);
    CHARGED
        .try_update(Ordering::AcqRel, Ordering::Relaxed, |used| {
            used.checked_add(charge)
                .filter(|&total| total <= SHM_BUDGET)
        })
        .map_err(|_| Errno::ENOSPC)?;
    let charge = Charge(charge);
    let data = DmaBuffer::new_scatter(length, DmaConstraints::below(1 << 47))
        .map_err(|_| Errno::ENOMEM)?;
    let credentials = ctx.process.credentials();
    let memory = Arc::new(SharedMemory {
        backing: Arc::new(Backing {
            data,
            _charge: charge,
        }),
        length,
        permissions: Permissions::new(credentials.uid, credentials.gid, 0o600),
    });
    ctx.files
        .insert(OpenFile::new(memory, flags(options)))
        .map(u64::from)
}
