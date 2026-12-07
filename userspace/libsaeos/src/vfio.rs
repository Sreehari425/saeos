//! Safe userspace wrapper around `/dev/vfio` for IOMMU-isolated PCI device
//! passthrough (explicit-IOVA DMA mapping, uncacheable BAR `mmap`, remapped
//! MSI IRQ delivery, and DMA fault/quarantine inspection).

use crate::descriptor::{self, POLLERR, POLLIN, PollFd};
use crate::errno::{Errno, Result, check};
use crate::raw;

#[path = "../../../shared/vfio_abi.rs"]
pub mod abi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfioInfo {
    pub backend: u32,
    pub flags: u32,
    pub aw_bits: u32,
    pub group_id: u32,
    pub domain_id: u32,
    pub fault_count: u64,
    pub mapped_pages: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarInfo {
    pub kind: u32,
    pub flags: u32,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BindInfo {
    pub group_id: u32,
    pub domain_id: u32,
    pub has_msi: bool,
    pub flr_supported: bool,
    pub member_count: u64,
    pub bars: [BarInfo; 6],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IrqInfo {
    pub vector: u32,
    pub remapped: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaultInfo {
    pub quarantined: bool,
    pub has_last: bool,
    pub fault_count: u64,
    pub last_iova: u64,
    pub last_source_id: u32,
    pub last_reason: u32,
    pub last_is_write: bool,
}

/// An `mmap`ed PCI MMIO BAR region; unmapped automatically on drop.
pub struct MappedBar {
    ptr: *mut u8,
    len: usize,
}

impl MappedBar {
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Volatile 32-bit MMIO read at byte `offset`.
    pub fn read32(&self, offset: usize) -> u32 {
        assert!(
            offset.checked_add(4).is_some_and(|end| end <= self.len) && offset.is_multiple_of(4)
        );
        unsafe { core::ptr::read_volatile(self.ptr.add(offset) as *const u32) }
    }

    /// Volatile 32-bit MMIO write at byte `offset`.
    pub fn write32(&self, offset: usize, value: u32) {
        assert!(
            offset.checked_add(4).is_some_and(|end| end <= self.len) && offset.is_multiple_of(4)
        );
        unsafe { core::ptr::write_volatile(self.ptr.add(offset) as *mut u32, value) }
    }

    /// Volatile 64-bit MMIO read at byte `offset`.
    pub fn read64(&self, offset: usize) -> u64 {
        assert!(
            offset.checked_add(8).is_some_and(|end| end <= self.len) && offset.is_multiple_of(8)
        );
        unsafe { core::ptr::read_volatile(self.ptr.add(offset) as *const u64) }
    }

    /// Volatile 64-bit MMIO write at byte `offset`.
    pub fn write64(&self, offset: usize, value: u64) {
        assert!(
            offset.checked_add(8).is_some_and(|end| end <= self.len) && offset.is_multiple_of(8)
        );
        unsafe { core::ptr::write_volatile(self.ptr.add(offset) as *mut u64, value) }
    }
}

impl Drop for MappedBar {
    fn drop(&mut self) {
        let _ = raw::munmap(self.ptr as u64, self.len as u64);
    }
}

/// Open `/dev/vfio` container session.
pub struct VfioDevice {
    fd: u32,
}

impl VfioDevice {
    pub fn open() -> Result<Self> {
        let fd = check(raw::open(
            b"/dev/vfio\0",
            raw::O_RDWR | u64::from(crate::descriptor::O_CLOEXEC),
        ))? as u32;
        Ok(Self { fd })
    }

    pub fn fd(&self) -> u32 {
        self.fd
    }

    pub fn info(&self) -> Result<VfioInfo> {
        let mut buf = [0u8; abi::GET_INFO_OUT_SIZE];
        check(raw::ioctl(self.fd, abi::GET_INFO, buf.as_mut_ptr() as u64))?;
        Ok(VfioInfo {
            backend: u32::from_le_bytes(buf[0..4].try_into().unwrap()),
            flags: u32::from_le_bytes(buf[4..8].try_into().unwrap()),
            aw_bits: u32::from_le_bytes(buf[8..12].try_into().unwrap()),
            group_id: u32::from_le_bytes(buf[12..16].try_into().unwrap()),
            domain_id: u32::from_le_bytes(buf[16..20].try_into().unwrap()),
            fault_count: u64::from_le_bytes(buf[24..32].try_into().unwrap()),
            mapped_pages: u64::from_le_bytes(buf[32..40].try_into().unwrap()),
        })
    }

    pub fn bind_pci(&self, segment: u16, bus: u8, device: u8, function: u8) -> Result<BindInfo> {
        let mut buf = [0u8; abi::BIND_DEVICE_OUT_SIZE];
        buf[0..2].copy_from_slice(&segment.to_le_bytes());
        buf[2] = bus;
        buf[3] = device;
        buf[4] = function;
        check(raw::ioctl(
            self.fd,
            abi::BIND_DEVICE,
            buf.as_mut_ptr() as u64,
        ))?;
        let mut bars = [BarInfo {
            kind: 0,
            flags: 0,
            size: 0,
        }; 6];
        for (i, slot) in bars.iter_mut().enumerate() {
            let base = 24 + i * 16;
            *slot = BarInfo {
                kind: u32::from_le_bytes(buf[base..base + 4].try_into().unwrap()),
                flags: u32::from_le_bytes(buf[base + 4..base + 8].try_into().unwrap()),
                size: u64::from_le_bytes(buf[base + 8..base + 16].try_into().unwrap()),
            };
        }
        Ok(BindInfo {
            group_id: u32::from_le_bytes(buf[0..4].try_into().unwrap()),
            domain_id: u32::from_le_bytes(buf[4..8].try_into().unwrap()),
            has_msi: u32::from_le_bytes(buf[8..12].try_into().unwrap()) != 0,
            flr_supported: u32::from_le_bytes(buf[12..16].try_into().unwrap()) != 0,
            member_count: u64::from_le_bytes(buf[16..24].try_into().unwrap()),
            bars,
        })
    }

    pub fn map_bar(&self, bar_index: usize, size: u64) -> Result<MappedBar> {
        if bar_index >= 6 || size == 0 {
            return Err(Errno::EINVAL);
        }
        let offset = (bar_index as u64) * abi::BAR_MMAP_STRIDE;
        let addr = check(raw::mmap_file(
            size,
            raw::PROT_READ | raw::PROT_WRITE,
            raw::MAP_SHARED,
            self.fd,
            offset,
        ))?;
        Ok(MappedBar {
            ptr: addr as usize as *mut u8,
            len: size as usize,
        })
    }

    pub fn dma_map(&self, iova: u64, user_vaddr: u64, size: u64, flags: u64) -> Result<()> {
        let mut buf = [0u8; abi::DMA_MAP_IN_SIZE];
        buf[0..8].copy_from_slice(&iova.to_le_bytes());
        buf[8..16].copy_from_slice(&user_vaddr.to_le_bytes());
        buf[16..24].copy_from_slice(&size.to_le_bytes());
        buf[24..32].copy_from_slice(&flags.to_le_bytes());
        check(raw::ioctl(self.fd, abi::DMA_MAP, buf.as_mut_ptr() as u64))?;
        Ok(())
    }

    pub fn dma_unmap(&self, iova: u64, size: u64) -> Result<()> {
        let mut buf = [0u8; abi::DMA_UNMAP_IN_SIZE];
        buf[0..8].copy_from_slice(&iova.to_le_bytes());
        buf[8..16].copy_from_slice(&size.to_le_bytes());
        check(raw::ioctl(self.fd, abi::DMA_UNMAP, buf.as_mut_ptr() as u64))?;
        Ok(())
    }

    pub fn enable_irq(&self, target_cpu: u32) -> Result<IrqInfo> {
        let mut buf = [0u8; abi::ENABLE_IRQ_OUT_SIZE];
        buf[0..4].copy_from_slice(&target_cpu.to_le_bytes());
        check(raw::ioctl(
            self.fd,
            abi::ENABLE_IRQ,
            buf.as_mut_ptr() as u64,
        ))?;
        Ok(IrqInfo {
            vector: u32::from_le_bytes(buf[0..4].try_into().unwrap()),
            remapped: u32::from_le_bytes(buf[4..8].try_into().unwrap()) != 0,
        })
    }

    pub fn disable_irq(&self) -> Result<()> {
        check(raw::ioctl(self.fd, abi::DISABLE_IRQ, 0))?;
        Ok(())
    }

    pub fn poll_events(&self, timeout_ms: i32) -> Result<i16> {
        let mut pfd = [PollFd {
            fd: self.fd as i32,
            events: POLLIN | POLLERR,
            revents: 0,
        }];
        let _ = descriptor::poll(&mut pfd, timeout_ms)?;
        Ok(pfd[0].revents)
    }

    pub fn read_irq_count(&self) -> Result<u64> {
        let mut buf = [0u8; 8];
        let n = check(raw::read(self.fd, &mut buf))?;
        if n != 8 {
            return Err(Errno::EIO);
        }
        Ok(u64::from_le_bytes(buf))
    }

    pub fn faults(&self) -> Result<FaultInfo> {
        let mut buf = [0u8; abi::GET_FAULTS_OUT_SIZE];
        check(raw::ioctl(
            self.fd,
            abi::GET_FAULTS,
            buf.as_mut_ptr() as u64,
        ))?;
        Ok(FaultInfo {
            quarantined: u32::from_le_bytes(buf[0..4].try_into().unwrap()) != 0,
            has_last: u32::from_le_bytes(buf[4..8].try_into().unwrap()) != 0,
            fault_count: u64::from_le_bytes(buf[8..16].try_into().unwrap()),
            last_iova: u64::from_le_bytes(buf[16..24].try_into().unwrap()),
            last_source_id: u32::from_le_bytes(buf[24..28].try_into().unwrap()),
            last_reason: u32::from_le_bytes(buf[28..32].try_into().unwrap()),
            last_is_write: u32::from_le_bytes(buf[32..36].try_into().unwrap()) != 0,
        })
    }

    pub fn reset(&self, clear_quarantine: bool) -> Result<()> {
        let mut buf = [0u8; abi::RESET_DEVICE_IN_SIZE];
        buf[0..4].copy_from_slice(&u32::from(clear_quarantine).to_le_bytes());
        check(raw::ioctl(
            self.fd,
            abi::RESET_DEVICE,
            buf.as_mut_ptr() as u64,
        ))?;
        Ok(())
    }
}

impl Drop for VfioDevice {
    fn drop(&mut self) {
        let _ = raw::close(self.fd);
    }
}
