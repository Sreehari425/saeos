//! Pathname local sockets and fixed-size shared memory for application IPC.
use crate::errno::{Errno, Result, check};
use crate::raw::{self, nr};

const AF_UNIX: u64 = 1;
const STREAM: u64 = 1;
const CMSG_CLOEXEC: u64 = 0x4000_0000;

fn call(number: u64, a: u64, b: u64, c: u64) -> Result<u64> {
    check(unsafe { raw::syscall3(number, a, b, c) })
}

fn with_address(path: &str, operation: impl FnOnce(u64, u64) -> Result<u64>) -> Result<()> {
    let length = path.len();
    if length == 0 || length > 107 || path.as_bytes().contains(&0) {
        return Err(Errno::EINVAL);
    }
    let mut address = [0; 110];
    address[0] = AF_UNIX as u8;
    address[2..2 + length].copy_from_slice(path.as_bytes());
    operation(address.as_ptr() as u64, (3 + length) as u64).map(|_| ())
}

/// An owned local stream descriptor.
pub struct LocalStream(u32);

impl LocalStream {
    fn new() -> Result<Self> {
        call(
            nr::SOCKET,
            AF_UNIX,
            STREAM | u64::from(crate::descriptor::O_CLOEXEC),
            0,
        )
        .map(|fd| Self(fd as u32))
    }

    pub fn connect(path: &str) -> Result<Self> {
        let stream = Self::new()?;
        with_address(path, |address, length| {
            call(nr::CONNECT, stream.0.into(), address, length)
        })?;
        Ok(stream)
    }

    pub fn fd(&self) -> u32 {
        self.0
    }

    pub fn read(&self, bytes: &mut [u8]) -> Result<usize> {
        check(raw::read(self.0, bytes)).map(|count| count as usize)
    }

    pub fn write(&self, bytes: &[u8]) -> Result<usize> {
        check(raw::write(self.0, bytes)).map(|count| count as usize)
    }

    pub fn send_shared(&self, byte: u8, memory: &SharedMemory) -> Result<()> {
        let mut control = [0; 24];
        control[..8].copy_from_slice(&20u64.to_le_bytes());
        control[8..16].copy_from_slice(&[1, 0, 0, 0, 1, 0, 0, 0]);
        control[16..20].copy_from_slice(&memory.fd.to_le_bytes());
        let iovec = [&byte as *const u8 as u64, 1];
        let header = [
            0,
            0,
            iovec.as_ptr() as u64,
            1,
            control.as_ptr() as u64,
            24,
            0,
        ];
        call(nr::SENDMSG, self.0.into(), header.as_ptr() as u64, 0).map(|_| ())
    }

    pub fn receive_shared(&self) -> Result<Option<(u8, SharedMemory)>> {
        let mut control = [0u8; 24];
        let mut byte = 0u8;
        let iovec = [&mut byte as *mut u8 as u64, 1];
        let mut header = [
            0,
            0,
            iovec.as_ptr() as u64,
            1,
            control.as_mut_ptr() as u64,
            20,
            0,
        ];
        let count = call(
            nr::RECVMSG,
            self.0.into(),
            header.as_mut_ptr() as u64,
            CMSG_CLOEXEC,
        )?;
        if count == 0 {
            return Ok(None);
        }
        if header[5] == 0 {
            return Err(Errno::EINVAL);
        }
        let fd = u32::from_le_bytes(control[16..20].try_into().unwrap());
        if header[6] as u32 & 8 != 0 {
            raw::close(fd);
            return Err(Errno::EMSGSIZE);
        }
        let mut stat = [0u8; 144];
        let result = call(nr::FSTAT, fd.into(), stat.as_mut_ptr() as u64, 0);
        if let Err(error) = result {
            raw::close(fd);
            return Err(error);
        }
        let length = u64::from_le_bytes(stat[48..56].try_into().unwrap()) as usize;
        Ok(Some((byte, SharedMemory { fd, length })))
    }
}

impl Drop for LocalStream {
    fn drop(&mut self) {
        raw::close(self.0);
    }
}

pub struct LocalListener(LocalStream);

impl LocalListener {
    /// The caller owns the pathname and removes it when finished.
    pub fn bind(path: &str) -> Result<Self> {
        let socket = LocalStream::new()?;
        with_address(path, |address, length| {
            call(nr::BIND, socket.0.into(), address, length)
        })?;
        call(nr::LISTEN, socket.0.into(), 8, 0)?;
        Ok(Self(socket))
    }

    pub fn accept(&self) -> Result<LocalStream> {
        check(unsafe {
            raw::syscall6(
                nr::ACCEPT4,
                [
                    self.0.0.into(),
                    0,
                    0,
                    u64::from(crate::descriptor::O_CLOEXEC),
                    0,
                    0,
                ],
            )
        })
        .map(|fd| LocalStream(fd as u32))
    }

    pub fn fd(&self) -> u32 {
        self.0.fd()
    }
}

pub struct SharedMemory {
    fd: u32,
    length: usize,
}

impl SharedMemory {
    pub fn new(length: usize) -> Result<Self> {
        let fd = call(
            nr::SAEOS_SHM_CREATE,
            length as u64,
            u64::from(crate::descriptor::O_CLOEXEC),
            0,
        )? as u32;
        Ok(Self { fd, length })
    }

    pub fn map(&self, writable: bool) -> Result<SharedMapping> {
        let protection = raw::PROT_READ | if writable { raw::PROT_WRITE } else { 0 };
        let address = check(raw::mmap_file(
            self.length as u64,
            protection,
            raw::MAP_SHARED,
            self.fd,
            0,
        ))?;
        Ok(SharedMapping {
            address: address as *mut u8,
            length: self.length,
        })
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        raw::close(self.fd);
    }
}

pub struct SharedMapping {
    address: *mut u8,
    length: usize,
}

impl SharedMapping {
    /// Synchronize access with the peer before dereferencing this pointer.
    pub fn as_ptr(&self) -> *mut u8 {
        self.address
    }
    pub fn size(&self) -> usize {
        self.length
    }
}

impl Drop for SharedMapping {
    fn drop(&mut self) {
        raw::munmap(self.address as u64, self.length as u64);
    }
}
