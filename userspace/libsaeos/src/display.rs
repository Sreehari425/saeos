//! The native SaeOS display interface, for querying and controlling /dev/displayN.

use crate::descriptor::{self, O_CLOEXEC, O_NONBLOCK, POLLIN, PollFd};
use crate::errno::{Errno, Result, check};
use crate::raw;

#[path = "../../../shared/graphics/display_abi.rs"]
pub mod abi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputInfo {
    pub index: u32,
    pub capabilities: u32,
    pub pci: Option<(u8, u8, u8)>,
    pub mode_count: u32,
    pub current_mode: u32,
    name: [u8; 32],
    name_len: usize,
}

impl OutputInfo {
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("display")
    }

    pub fn supports_modeset(&self) -> bool {
        self.capabilities & abi::CAP_MODESET != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferInfo {
    pub handle: u32,
    pub mode: Mode,
    /// Bytes including row padding, before rounding up to a page.
    pub size: u64,
    pub offset: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Completion {
    pub cookie: u64,
    pub buffer: u32,
    pub retired: Option<u32>,
}

pub struct Display {
    fd: u32,
}

impl Display {
    pub fn open(path: &str) -> Result<Self> {
        Self::open_flags(path, raw::O_RDWR)
    }

    pub fn open_query(path: &str) -> Result<Self> {
        Self::open_flags(path, raw::O_RDONLY)
    }

    fn open_flags(path: &str, flags: u64) -> Result<Self> {
        let fd = check(raw::open(
            &crate::io::c_path(path)?,
            flags | u64::from(O_CLOEXEC | O_NONBLOCK),
        ))?;
        Ok(Self { fd: fd as u32 })
    }

    pub fn fd(&self) -> u32 {
        self.fd
    }

    fn ioctl(&self, request: u64, record: &mut [u8]) -> Result<u64> {
        check(raw::ioctl(self.fd, request, record.as_mut_ptr() as u64))
    }

    pub fn output(&self) -> Result<OutputInfo> {
        let mut record = [0; abi::OUTPUT_SIZE];
        self.ioctl(abi::GET_OUTPUT, &mut record)?;
        if abi::word(&record, 0) != abi::ABI_VERSION {
            return Err(Errno::EOPNOTSUPP);
        }
        let pci = abi::word(&record, 3);
        let [_, bus, device, function] = pci.to_be_bytes();
        Ok(OutputInfo {
            index: abi::word(&record, 1),
            capabilities: abi::word(&record, 2),
            pci: (pci != abi::PCI_ABSENT).then_some((bus, device, function)),
            mode_count: abi::word(&record, 4),
            current_mode: abi::word(&record, 5),
            name: record[32..].try_into().unwrap(),
            name_len: (abi::word(&record, 6) as usize).min(32),
        })
    }

    pub fn mode(&self, id: u32) -> Result<Mode> {
        let mut record = [0; abi::MODE_SIZE];
        abi::set_words(&mut record, &[id]);
        self.ioctl(abi::GET_MODE, &mut record)?;
        Ok(decode_mode(&record))
    }

    pub fn acquire(&self) -> Result<()> {
        check(raw::ioctl(self.fd, abi::ACQUIRE, 0)).map(|_| ())
    }

    pub fn release(&self) -> Result<()> {
        check(raw::ioctl(self.fd, abi::RELEASE, 0)).map(|_| ())
    }

    pub fn allocate(&self, mode: u32) -> Result<BufferInfo> {
        let handle = self.ioctl(abi::ALLOCATE, &mut mode.to_le_bytes())? as u32;
        self.buffer(handle).inspect_err(|_| {
            let _ = self.destroy(handle);
        })
    }

    pub fn buffer(&self, handle: u32) -> Result<BufferInfo> {
        let mut record = [0; abi::BUFFER_SIZE];
        abi::set_words(&mut record, &[handle]);
        self.ioctl(abi::GET_BUFFER, &mut record)?;
        Ok(BufferInfo {
            handle: abi::word(&record, 0),
            mode: decode_mode(&record[4..]),
            size: abi::wide(&record, 24),
            offset: abi::wide(&record, 32),
        })
    }

    pub fn map_buffer(&self, handle: u32) -> Result<MappedBuffer> {
        let info = self.buffer(handle)?;
        let length = info.size.next_multiple_of(4096);
        let address = check(raw::mmap_file(
            length,
            raw::PROT_READ | raw::PROT_WRITE,
            raw::MAP_SHARED,
            self.fd,
            info.offset,
        ))?;
        Ok(MappedBuffer {
            address: address as *mut u8,
            length,
            info,
        })
    }

    pub fn destroy(&self, handle: u32) -> Result<()> {
        self.ioctl(abi::DESTROY, &mut handle.to_le_bytes())
            .map(|_| ())
    }

    pub fn test_commit(&self, mode: u32, handle: u32) -> Result<()> {
        self.commit_flags(mode, handle, 0, abi::COMMIT_TEST_ONLY)
    }

    pub fn commit(&self, mode: u32, handle: u32, cookie: u64) -> Result<()> {
        self.commit_flags(mode, handle, cookie, 0)
    }

    fn commit_flags(&self, mode: u32, handle: u32, cookie: u64, flags: u32) -> Result<()> {
        let mut record = [0; abi::COMMIT_SIZE];
        abi::set_words(&mut record, &[mode, handle, flags, 0]);
        abi::set_wide(&mut record, 16, cookie);
        self.ioctl(abi::COMMIT, &mut record).map(|_| ())
    }

    pub fn read_completion(&self) -> Result<Completion> {
        let mut record = [0; abi::EVENT_SIZE];
        let count = check(raw::read(self.fd, &mut record))? as usize;
        if count != record.len() {
            return Err(Errno::EIO);
        }
        let retired = abi::word(&record, 3);
        Ok(Completion {
            cookie: abi::wide(&record, 0),
            buffer: abi::word(&record, 2),
            retired: (retired != 0).then_some(retired),
        })
    }

    pub fn wait_completion(&self) -> Result<Completion> {
        loop {
            descriptor::poll(&mut [PollFd::new(self.fd as i32, POLLIN)], -1)?;
            match self.read_completion() {
                Err(Errno::EAGAIN) => continue,
                result => return result,
            }
        }
    }
}

fn decode_mode(record: &[u8]) -> Mode {
    Mode {
        id: abi::word(record, 0),
        width: abi::word(record, 1),
        height: abi::word(record, 2),
        stride: abi::word(record, 3),
        format: abi::word(record, 4),
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        raw::close(self.fd);
    }
}

/// Shared CPU pixels, with a mapping lifetime independent of the display fd.
pub struct MappedBuffer {
    address: *mut u8,
    length: u64,
    info: BufferInfo,
}

impl MappedBuffer {
    pub fn info(&self) -> BufferInfo {
        self.info
    }

    /// An address for raw pixel access. Finish writing before committing.
    pub fn as_ptr(&self) -> *mut u8 {
        self.address
    }

    pub fn fill(&mut self, rgb: u32) {
        let mode = self.info.mode;
        let rgb = rgb & 0x00ff_ffff;
        let pixel = if mode.format == abi::FORMAT_RGBX8888 {
            ((rgb & 0xff) << 16) | (rgb & 0xff00) | (rgb >> 16)
        } else {
            rgb
        };
        for row in 0..mode.height as usize {
            let pixels = unsafe { self.address.add(row * mode.stride as usize).cast::<u32>() };
            for x in 0..mode.width as usize {
                unsafe { pixels.add(x).write_volatile(pixel.to_le()) };
            }
        }
    }
}

impl Drop for MappedBuffer {
    fn drop(&mut self) {
        raw::munmap(self.address as u64, self.length);
    }
}
