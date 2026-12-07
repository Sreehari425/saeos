//! Native display control through /dev/displayN and /dev/gpu/N/modeset.

use alloc::vec::Vec;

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
        Ok(Self {
            fd: open_fd(path, flags)?,
        })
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
        decode_output(&record, abi::ABI_VERSION)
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
        Ok(decode_buffer(&record))
    }

    pub fn map_buffer(&self, handle: u32) -> Result<MappedBuffer> {
        map(self.fd, self.buffer(handle)?)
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
        read_record(self.fd, &mut record)?;
        let retired = abi::word(&record, 3);
        Ok(Completion {
            cookie: abi::wide(&record, 0),
            buffer: abi::word(&record, 2),
            retired: (retired != 0).then_some(retired),
        })
    }

    pub fn wait_completion(&self) -> Result<Completion> {
        wait_event(self.fd, || self.read_completion())
    }
}

fn open_fd(path: &str, flags: u64) -> Result<u32> {
    check(raw::open(
        &crate::io::c_path(path)?,
        flags | u64::from(O_CLOEXEC | O_NONBLOCK),
    ))
    .map(|fd| fd as u32)
}

fn decode_output(record: &[u8], version: u32) -> Result<OutputInfo> {
    if abi::word(record, 0) != version {
        return Err(Errno::EOPNOTSUPP);
    }
    let pci = abi::word(record, 3);
    let [_, bus, device, function] = pci.to_be_bytes();
    Ok(OutputInfo {
        index: abi::word(record, 1),
        capabilities: abi::word(record, 2),
        pci: (pci != abi::PCI_ABSENT).then_some((bus, device, function)),
        mode_count: abi::word(record, 4),
        current_mode: abi::word(record, 5),
        name: record[32..64].try_into().unwrap(),
        name_len: (abi::word(record, 6) as usize).min(32),
    })
}

fn decode_buffer(record: &[u8]) -> BufferInfo {
    BufferInfo {
        handle: abi::word(record, 0),
        mode: decode_mode(&record[4..]),
        size: abi::wide(record, 24),
        offset: abi::wide(record, 32),
    }
}

fn map(fd: u32, info: BufferInfo) -> Result<MappedBuffer> {
    let length = info.size.next_multiple_of(4096);
    let address = check(raw::mmap_file(
        length,
        raw::PROT_READ | raw::PROT_WRITE,
        raw::MAP_SHARED,
        fd,
        info.offset,
    ))?;
    Ok(MappedBuffer {
        address: address as *mut u8,
        length,
        info,
    })
}

fn read_record(fd: u32, record: &mut [u8]) -> Result<()> {
    if check(raw::read(fd, record))? as usize != record.len() {
        return Err(Errno::EIO);
    }
    Ok(())
}

fn wait_event<T>(fd: u32, mut read: impl FnMut() -> Result<T>) -> Result<T> {
    loop {
        descriptor::poll(&mut [PollFd::new(fd as i32, POLLIN)], -1)?;
        match read() {
            Err(Errno::EAGAIN) => continue,
            result => return result,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuInfo {
    pub index: u32,
    pub capabilities: u32,
    pub pci: Option<(u8, u8, u8)>,
    pub output_count: u32,
    name: [u8; 32],
    name_len: usize,
}

impl GpuInfo {
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("GPU")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuOutputInfo {
    /// GPU-local output ID, independent of the /dev/displayN index.
    pub id: u32,
    pub info: OutputInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuBufferInfo {
    pub output: u32,
    pub info: BufferInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuUpdate {
    pub output: u32,
    pub mode: u32,
    pub buffer: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputCompletion {
    pub output: u32,
    pub buffer: u32,
    pub retired: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuCompletion {
    pub cookie: u64,
    pub outputs: Vec<OutputCompletion>,
}

/// The rectangle is relative to this buffer's previous upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Damage {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentUpdate {
    Frame {
        update: GpuUpdate,
        damage: Option<Damage>,
    },
    Disable {
        output: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentResult {
    pub cookie: u64,
    pub completed_ns: u64,
    pub status: Result<()>,
    pub outputs: Vec<OutputCompletion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostOutput {
    pub id: u32,
    pub size: Option<(u32, u32)>,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topology {
    pub generation: u64,
    pub outputs: Vec<HostOutput>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeatEvent {
    Activated,
    Deactivated,
    Key { code: u32, pressed: bool },
    Pointer { dx: i32, dy: i32, buttons: u32 },
    InputLost,
}

pub struct GraphicalSeat(u32);

impl GraphicalSeat {
    pub fn acquire(tty: u32) -> Result<Self> {
        check(raw::ioctl(tty, abi::VT_ACQUIRE, 0)).map(|fd| Self(fd as u32))
    }

    pub fn fd(&self) -> u32 {
        self.0
    }

    pub fn open_gpu(&self, index: u32) -> Result<GpuDisplay> {
        check(raw::ioctl(self.0, abi::VT_OPEN_GPU, index.into()))
            .map(|fd| GpuDisplay { fd: fd as u32 })
    }

    pub fn read_event(&self) -> Result<SeatEvent> {
        let mut record = [0; 24];
        read_record(self.0, &mut record)?;
        let [a, b, c] = [3, 4, 5].map(|index| abi::word(&record, index));
        match abi::word(&record, 2) {
            1 => Ok(SeatEvent::Activated),
            2 => Ok(SeatEvent::Deactivated),
            3 => Ok(SeatEvent::Key {
                code: a,
                pressed: b != 0,
            }),
            4 => Ok(SeatEvent::Pointer {
                dx: a as i32,
                dy: b as i32,
                buttons: c,
            }),
            5 => Ok(SeatEvent::InputLost),
            _ => Err(Errno::EIO),
        }
    }

    pub fn wait_event(&self) -> Result<SeatEvent> {
        wait_event(self.0, || self.read_event())
    }
}

impl Drop for GraphicalSeat {
    fn drop(&mut self) {
        raw::close(self.0);
    }
}

/// A modesetting session on /dev/gpu/N/modeset.
pub struct GpuDisplay {
    fd: u32,
}

impl GpuDisplay {
    pub fn open(path: &str) -> Result<Self> {
        Ok(Self {
            fd: open_fd(path, raw::O_RDWR)?,
        })
    }

    pub fn open_query(path: &str) -> Result<Self> {
        Ok(Self {
            fd: open_fd(path, raw::O_RDONLY)?,
        })
    }

    pub fn fd(&self) -> u32 {
        self.fd
    }

    fn ioctl(&self, request: u64, record: &mut [u8]) -> Result<u64> {
        check(raw::ioctl(self.fd, request, record.as_mut_ptr() as u64))
    }

    pub fn info(&self) -> Result<GpuInfo> {
        let mut record = [0; abi::GPU_INFO_SIZE];
        self.ioctl(abi::GPU_INFO, &mut record)?;
        let info = decode_output(&record, abi::GPU_ABI_VERSION)?;
        Ok(GpuInfo {
            index: info.index,
            capabilities: info.capabilities,
            pci: info.pci,
            output_count: info.mode_count,
            name: info.name,
            name_len: info.name_len,
        })
    }

    /// Enumerate by ordinal. The returned ID is used in claims and commits.
    pub fn output(&self, ordinal: u32) -> Result<GpuOutputInfo> {
        let mut record = [0; abi::GPU_OUTPUT_SIZE];
        abi::set_words(&mut record, &[ordinal]);
        self.ioctl(abi::GPU_OUTPUT, &mut record)?;
        Ok(GpuOutputInfo {
            id: abi::word(&record, 0),
            info: decode_output(&record[8..], abi::ABI_VERSION)?,
        })
    }

    pub fn mode(&self, output: u32, id: u32) -> Result<Mode> {
        let mut record = [0; abi::GPU_MODE_SIZE];
        abi::set_words(&mut record, &[output, id]);
        self.ioctl(abi::GPU_MODE, &mut record)?;
        Ok(decode_mode(&record[4..]))
    }

    /// Add the given outputs to this session's claim as one operation.
    pub fn claim(&self, outputs: &[u32]) -> Result<()> {
        let mut mask = 0u32;
        for &output in outputs {
            if output as usize >= abi::GPU_MAX_OUTPUTS {
                return Err(Errno::EINVAL);
            }
            mask |= 1 << output;
        }
        self.ioctl(abi::GPU_CLAIM, &mut mask.to_le_bytes())
            .map(|_| ())
    }

    pub fn release(&self) -> Result<()> {
        check(raw::ioctl(self.fd, abi::RELEASE, 0)).map(|_| ())
    }

    pub fn allocate(&self, output: u32, mode: u32) -> Result<GpuBufferInfo> {
        let mut record = [0; 8];
        abi::set_words(&mut record, &[output, mode]);
        let handle = self.ioctl(abi::GPU_ALLOCATE, &mut record)? as u32;
        self.buffer(handle).inspect_err(|_| {
            let _ = self.destroy(handle);
        })
    }

    pub fn buffer(&self, handle: u32) -> Result<GpuBufferInfo> {
        let mut record = [0; abi::GPU_BUFFER_SIZE];
        abi::set_words(&mut record, &[handle]);
        self.ioctl(abi::GPU_BUFFER, &mut record)?;
        Ok(GpuBufferInfo {
            output: abi::word(&record, 0),
            info: decode_buffer(&record[8..]),
        })
    }

    pub fn map_buffer(&self, handle: u32) -> Result<MappedBuffer> {
        map(self.fd, self.buffer(handle)?.info)
    }

    pub fn destroy(&self, handle: u32) -> Result<()> {
        self.ioctl(abi::DESTROY, &mut handle.to_le_bytes())
            .map(|_| ())
    }

    pub fn test_commit(&self, updates: &[GpuUpdate]) -> Result<()> {
        self.commit_flags(updates, 0, abi::COMMIT_TEST_ONLY)
    }

    pub fn commit(&self, updates: &[GpuUpdate], cookie: u64) -> Result<()> {
        self.commit_flags(updates, cookie, 0)
    }

    fn commit_flags(&self, updates: &[GpuUpdate], cookie: u64, flags: u32) -> Result<()> {
        if !(1..=abi::GPU_MAX_OUTPUTS).contains(&updates.len()) {
            return Err(Errno::EINVAL);
        }
        let mut record = [0; abi::GPU_COMMIT_SIZE];
        abi::set_words(&mut record, &[flags, updates.len() as u32]);
        abi::set_wide(&mut record, 8, cookie);
        for (update, entry) in updates
            .iter()
            .zip(record[16..].as_chunks_mut::<{ abi::GPU_ENTRY_SIZE }>().0)
        {
            abi::set_words(entry, &[update.output, update.mode, update.buffer, 0]);
        }
        self.ioctl(abi::GPU_COMMIT, &mut record).map(|_| ())
    }

    /// Read a coherent snapshot and acknowledge pending POLLPRI notifications.
    pub fn topology(&self) -> Result<Topology> {
        let count = self.info()?.output_count as usize;
        let mut record = [0; abi::GPU_TOPOLOGY_SIZE];
        self.ioctl(abi::GPU_TOPOLOGY, &mut record)?;
        let outputs = record[8..]
            .as_chunks::<{ abi::GPU_ENTRY_SIZE }>()
            .0
            .iter()
            .take(count)
            .map(|entry| {
                let flags = abi::word(entry, 1);
                HostOutput {
                    id: abi::word(entry, 0),
                    size: (flags & abi::OUTPUT_CONNECTED != 0)
                        .then(|| (abi::word(entry, 2), abi::word(entry, 3))),
                    enabled: flags & abi::OUTPUT_ENABLED != 0,
                }
            })
            .collect();
        Ok(Topology {
            generation: abi::wide(&record, 0),
            outputs,
        })
    }

    pub fn submit(&self, generation: u64, updates: &[PresentUpdate], cookie: u64) -> Result<()> {
        self.submit_flags(generation, updates, cookie, 0)
    }

    pub fn test_submit(&self, generation: u64, updates: &[PresentUpdate]) -> Result<()> {
        self.submit_flags(generation, updates, 0, abi::COMMIT_TEST_ONLY)
    }

    fn submit_flags(
        &self,
        generation: u64,
        updates: &[PresentUpdate],
        cookie: u64,
        flags: u32,
    ) -> Result<()> {
        if !(1..=abi::GPU_MAX_OUTPUTS).contains(&updates.len()) {
            return Err(Errno::EINVAL);
        }
        let mut record = [0; abi::GPU_SUBMIT_SIZE];
        abi::set_words(&mut record, &[flags, updates.len() as u32]);
        abi::set_wide(&mut record, 8, cookie);
        abi::set_wide(&mut record, 16, generation);
        for (update, entry) in updates.iter().zip(
            record[24..]
                .as_chunks_mut::<{ abi::GPU_SUBMIT_ENTRY_SIZE }>()
                .0,
        ) {
            match update {
                PresentUpdate::Frame { update, damage } => {
                    let flags = if damage.is_some() {
                        abi::UPDATE_DAMAGE
                    } else {
                        0
                    };
                    abi::set_words(entry, &[update.output, update.mode, update.buffer, flags]);
                    if let Some(damage) = damage {
                        abi::set_words(
                            &mut entry[16..],
                            &[damage.x, damage.y, damage.width, damage.height],
                        );
                    }
                }
                PresentUpdate::Disable { output } => {
                    abi::set_words(entry, &[*output, 0, 0, abi::UPDATE_DISABLE]);
                }
            }
        }
        self.ioctl(abi::GPU_SUBMIT, &mut record).map(|_| ())
    }

    pub fn read_present_result(&self) -> Result<PresentResult> {
        let mut record = [0; abi::GPU_RESULT_SIZE];
        self.ioctl(abi::GPU_RESULT, &mut record)?;
        let status = abi::word(&record, 4) as i32;
        let outputs = record[24..]
            .as_chunks::<{ abi::GPU_ENTRY_SIZE }>()
            .0
            .iter()
            .take(abi::word(&record, 5) as usize)
            .map(|entry| {
                let retired = abi::word(entry, 2);
                OutputCompletion {
                    output: abi::word(entry, 0),
                    buffer: abi::word(entry, 1),
                    retired: (retired != 0).then_some(retired),
                }
            })
            .collect();
        Ok(PresentResult {
            cookie: abi::wide(&record, 0),
            completed_ns: abi::wide(&record, 8),
            status: if status == 0 {
                Ok(())
            } else {
                Err(Errno(status))
            },
            outputs,
        })
    }

    pub fn wait_present_result(&self) -> Result<PresentResult> {
        wait_event(self.fd, || self.read_present_result())
    }

    pub fn read_completion(&self) -> Result<GpuCompletion> {
        let mut record = [0; abi::GPU_EVENT_SIZE];
        read_record(self.fd, &mut record)?;
        let count = abi::word(&record, 2) as usize;
        if !(1..=abi::GPU_MAX_OUTPUTS).contains(&count) {
            return Err(Errno::EIO);
        }
        let outputs = record[16..].as_chunks::<{ abi::GPU_ENTRY_SIZE }>().0[..count]
            .iter()
            .map(|entry| {
                let retired = abi::word(entry, 2);
                OutputCompletion {
                    output: abi::word(entry, 0),
                    buffer: abi::word(entry, 1),
                    retired: (retired != 0).then_some(retired),
                }
            })
            .collect();
        Ok(GpuCompletion {
            cookie: abi::wide(&record, 0),
            outputs,
        })
    }

    pub fn wait_completion(&self) -> Result<GpuCompletion> {
        wait_event(self.fd, || self.read_completion())
    }
}

impl Drop for GpuDisplay {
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
