//! Native local IPC using the x86-64 UNIX socket and ancillary-data layouts.
use super::{Context, UserMemory, fd};
use crate::fs::credentials::Permissions;
use crate::fs::file::OpenFile;
use crate::fs::inode::{DeviceMapping, InodeKind};
use crate::fs::local::{MAX_MESSAGE, PeerCred, Socket};
use crate::fs::lock::Mutex;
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
const MAX_CONTROL_LEN: usize = 256;
const SOL_SOCKET: u64 = 1;
const SO_TYPE: u64 = 3;
const SO_ERROR: u64 = 4;
const SO_PEERCRED: u64 = 17;
const MFD_CLOEXEC: u64 = 1;
const MFD_ALLOW_SEALING: u64 = 2;

fn caller_cred<M: UserMemory>(ctx: &Context<M>) -> PeerCred {
    let creds = ctx.process.credentials();
    PeerCred {
        pid: ctx.process.getpid() as u32,
        uid: creds.uid,
        gid: creds.gid,
    }
}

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

pub fn socketpair<M: UserMemory>(
    ctx: &Context<M>,
    domain: u64,
    kind: u64,
    protocol: u64,
    sv: u64,
) -> FsResult<u64> {
    if domain != UNIX {
        return Err(Errno::EAFNOSUPPORT);
    }
    if kind & !(NONBLOCK | CLOEXEC) != 1 || protocol != 0 {
        return Err(Errno::EPROTONOSUPPORT);
    }
    let open = flags(kind);
    let [a, b] = Socket::pair(caller_cred(ctx));
    let [fd0, fd1] = ctx
        .files
        .insert_pair([OpenFile::new(a, open), OpenFile::new(b, open)])?;
    let mut bytes = [0u8; 8];
    bytes[..4].copy_from_slice(&fd0.to_le_bytes());
    bytes[4..].copy_from_slice(&fd1.to_le_bytes());
    if let Err(error) = ctx.memory.write(sv, &bytes) {
        let _ = ctx.files.remove(fd0);
        let _ = ctx.files.remove(fd1);
        return Err(error);
    }
    Ok(0)
}

pub fn getsockopt<M: UserMemory>(ctx: &Context<M>, args: [u64; 6]) -> FsResult<u64> {
    let [number, level, option, val_ptr, len_ptr, _] = args;
    let file = socket_file(ctx, number)?;
    if level != SOL_SOCKET {
        return Err(Errno::EOPNOTSUPP);
    }
    let mut len_bytes = [0u8; 4];
    ctx.memory.read(len_ptr, &mut len_bytes)?;
    let capacity = u32::from_le_bytes(len_bytes) as usize;
    match option {
        SO_PEERCRED => {
            if capacity < 12 {
                return Err(Errno::EINVAL);
            }
            let socket = file.inode.as_any().downcast_ref::<Socket>().unwrap();
            let cred = socket.peer_cred()?;
            let mut out = [0u8; 12];
            out[0..4].copy_from_slice(&cred.pid.to_le_bytes());
            out[4..8].copy_from_slice(&cred.uid.to_le_bytes());
            out[8..12].copy_from_slice(&cred.gid.to_le_bytes());
            ctx.memory.write(val_ptr, &out)?;
            ctx.memory.write(len_ptr, &12u32.to_le_bytes())?;
            Ok(0)
        }
        SO_TYPE => {
            if capacity < 4 {
                return Err(Errno::EINVAL);
            }
            ctx.memory.write(val_ptr, &1u32.to_le_bytes())?;
            ctx.memory.write(len_ptr, &4u32.to_le_bytes())?;
            Ok(0)
        }
        SO_ERROR => {
            if capacity < 4 {
                return Err(Errno::EINVAL);
            }
            ctx.memory.write(val_ptr, &0u32.to_le_bytes())?;
            ctx.memory.write(len_ptr, &4u32.to_le_bytes())?;
            Ok(0)
        }
        _ => Err(Errno::EOPNOTSUPP),
    }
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
    socket.connect(listener, caller_cred(ctx), file.nonblocking())?;
    Ok(0)
}

pub fn listen<M: UserMemory>(ctx: &Context<M>, number: u64, backlog: u64) -> FsResult<u64> {
    let file = socket_file(ctx, number)?;
    file.inode
        .as_any()
        .downcast_ref::<Socket>()
        .unwrap()
        .listen(backlog as usize, caller_cred(ctx))?;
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
        if !(20..=MAX_CONTROL_LEN).contains(&message.control_len) {
            return Err(Errno::EINVAL);
        }
        let mut control = [0; MAX_CONTROL_LEN];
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
        let fd_count = (size - 16) / 4;
        if fd_count > 32 {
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
            let fitting = rights
                .len()
                .min(message.control_len.saturating_sub(16) / 4)
                .min(32);
            ctx.files.receive_descriptors(
                &rights[..fitting],
                flags & CMSG_CLOEXEC != 0,
                |numbers| {
                    let mut used = 0;
                    if !numbers.is_empty() {
                        let mut control = [0; MAX_CONTROL_LEN];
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

impl Backing {
    fn allocate(length: usize) -> FsResult<Arc<Self>> {
        if !(1..=SHM_MAX).contains(&length) {
            return Err(Errno::EINVAL);
        }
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
        Ok(Arc::new(Self {
            data,
            _charge: charge,
        }))
    }
}

struct ShmInner {
    backing: Option<Arc<Backing>>,
    length: usize,
}

struct SharedMemory {
    inner: Mutex<ShmInner>,
    permissions: Permissions,
}

impl SharedMemory {
    fn resize_locked(inner: &mut ShmInner, new_length: usize) -> FsResult<()> {
        if new_length > SHM_MAX {
            return Err(Errno::EINVAL);
        }
        if new_length == 0 {
            inner.backing = None;
            inner.length = 0;
            return Ok(());
        }
        let need_alloc = inner
            .backing
            .as_ref()
            .is_none_or(|b| b.data.len() < new_length);
        if need_alloc {
            let new_backing = Backing::allocate(new_length)?;
            if let Some(old) = &inner.backing {
                let copy_len = inner.length.min(new_length);
                if copy_len != 0 {
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            old.data.as_ptr(),
                            new_backing.data.as_ptr(),
                            copy_len,
                        );
                    }
                }
            }
            inner.backing = Some(new_backing);
        } else if new_length > inner.length
            && let Some(backing) = &inner.backing
        {
            unsafe {
                core::ptr::write_bytes(
                    backing.data.as_ptr().add(inner.length),
                    0,
                    new_length - inner.length,
                );
            }
        }
        inner.length = new_length;
        Ok(())
    }
}

impl Inode for SharedMemory {
    fn stat(&self) -> Stat {
        let length = self.inner.lock().length;
        Stat {
            ino: 0,
            fs_id: 0,
            kind: InodeKind::File,
            size: length as u64,
            nlink: 0,
            mtime_ns: 0,
            permissions: self.permissions,
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let inner = self.inner.lock();
        let off = usize::try_from(offset).unwrap_or(usize::MAX);
        if off >= inner.length || buf.is_empty() {
            return Ok(0);
        }
        let Some(backing) = &inner.backing else {
            return Ok(0);
        };
        let count = buf.len().min(inner.length - off);
        unsafe {
            core::ptr::copy_nonoverlapping(backing.data.as_ptr().add(off), buf.as_mut_ptr(), count);
        }
        Ok(count)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> FsResult<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let off = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
        let end = off.checked_add(buf.len()).ok_or(Errno::EINVAL)?;
        let mut inner = self.inner.lock();
        if end > inner.length {
            Self::resize_locked(&mut inner, end)?;
        }
        let backing = inner.backing.as_ref().ok_or(Errno::EIO)?;
        unsafe {
            core::ptr::copy_nonoverlapping(buf.as_ptr(), backing.data.as_ptr().add(off), buf.len());
        }
        Ok(buf.len())
    }

    fn truncate(&self, size: u64) -> FsResult<()> {
        let new_length = usize::try_from(size).map_err(|_| Errno::EINVAL)?;
        let mut inner = self.inner.lock();
        Self::resize_locked(&mut inner, new_length)
    }

    fn mmap(&self, offset: u64, length: u64) -> FsResult<DeviceMapping> {
        const PAGE: usize = 4096;
        let inner = self.inner.lock();
        let end = offset.checked_add(length).ok_or(Errno::EINVAL)?;
        if inner.length == 0 || end > inner.length.next_multiple_of(PAGE) as u64 {
            return Err(Errno::EINVAL);
        }
        let backing = inner.backing.as_ref().ok_or(Errno::EINVAL)?;
        let first = offset as usize / PAGE;
        let count = (length as usize).div_ceil(PAGE);
        let frames = backing.data.scattered_frames().ok_or(Errno::EIO)?;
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
            owner: Some(backing.clone()),
        })
    }
}

pub fn shm_create<M: UserMemory>(ctx: &Context<M>, length: u64, options: u64) -> FsResult<u64> {
    if !(1..=SHM_MAX as u64).contains(&length) || options & !CLOEXEC != 0 {
        return Err(Errno::EINVAL);
    }
    let length = length as usize;
    let backing = Backing::allocate(length)?;
    let credentials = ctx.process.credentials();
    let memory = Arc::new(SharedMemory {
        inner: Mutex::new(ShmInner {
            backing: Some(backing),
            length,
        }),
        permissions: Permissions::new(credentials.uid, credentials.gid, 0o600),
    });
    ctx.files
        .insert(OpenFile::new(memory, flags(options)))
        .map(u64::from)
}

pub fn memfd_create<M: UserMemory>(ctx: &Context<M>, name_ptr: u64, mfd_flags: u64) -> FsResult<u64> {
    if mfd_flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING) != 0 {
        return Err(Errno::EINVAL);
    }
    // Validate the name pointer is readable (up to 249 bytes like Linux).
    if name_ptr == 0 {
        return Err(Errno::EFAULT);
    }
    let mut byte = [0u8; 1];
    ctx.memory.read(name_ptr, &mut byte)?;
    let mut open = OpenFlags::READ_WRITE;
    if mfd_flags & MFD_CLOEXEC != 0 {
        open = open | OpenFlags::CLOEXEC;
    }
    let credentials = ctx.process.credentials();
    let memory = Arc::new(SharedMemory {
        inner: Mutex::new(ShmInner {
            backing: None,
            length: 0,
        }),
        permissions: Permissions::new(credentials.uid, credentials.gid, 0o600),
    });
    ctx.files
        .insert(OpenFile::new(memory, open))
        .map(u64::from)
}
