//! Shared `/dev/vfio` ioctl request numbers, record sizes, and flags between
//! the SaeOS kernel and `libsaeos`.

pub const GET_INFO: u64 = 0x5601;
pub const BIND_DEVICE: u64 = 0x5602;
pub const DMA_MAP: u64 = 0x5603;
pub const DMA_UNMAP: u64 = 0x5604;
pub const ENABLE_IRQ: u64 = 0x5605;
pub const DISABLE_IRQ: u64 = 0x5606;
pub const GET_FAULTS: u64 = 0x5607;
pub const RESET_DEVICE: u64 = 0x5608;

pub const GET_INFO_OUT_SIZE: usize = 48;
pub const BIND_DEVICE_IN_SIZE: usize = 8;
pub const BIND_DEVICE_OUT_SIZE: usize = 120;
pub const DMA_MAP_IN_SIZE: usize = 32;
pub const DMA_UNMAP_IN_SIZE: usize = 16;
pub const ENABLE_IRQ_IN_SIZE: usize = 4;
pub const ENABLE_IRQ_OUT_SIZE: usize = 8;
pub const GET_FAULTS_OUT_SIZE: usize = 48;
pub const RESET_DEVICE_IN_SIZE: usize = 4;

/// Maximum ioctl record size across all VFIO requests.
pub const MAX_RECORD_SIZE: usize = BIND_DEVICE_OUT_SIZE;

/// `mmap` offset stride per PCI BAR index (`offset = (bar_index << 32) | intra_offset`).
pub const BAR_MMAP_STRIDE: u64 = 1u64 << 32;

/// `VFIO_DMA_MAP` access permission flags.
pub const DMA_READ: u64 = 1 << 0;
pub const DMA_WRITE: u64 = 1 << 1;

/// `VFIO_GET_INFO` backend kinds.
pub const BACKEND_NONE: u32 = 0;
pub const BACKEND_INTEL_VTD: u32 = 1;
pub const BACKEND_AMD_VI: u32 = 2;

/// `VFIO_GET_INFO` capability and session status flags.
pub const INFO_FLAG_2M: u32 = 1 << 0;
pub const INFO_FLAG_1G: u32 = 1 << 1;
pub const INFO_FLAG_IR: u32 = 1 << 2;
pub const INFO_FLAG_ATS: u32 = 1 << 3;
pub const INFO_FLAG_BOUND: u32 = 1 << 4;
pub const INFO_FLAG_QUARANTINED: u32 = 1 << 5;

/// `VFIO_BIND_DEVICE` BAR descriptor kinds and flags.
pub const BAR_KIND_NONE: u32 = 0;
pub const BAR_KIND_MEM: u32 = 1;
pub const BAR_KIND_IO: u32 = 2;
pub const BAR_FLAG_PREFETCHABLE: u32 = 1 << 0;
pub const BAR_FLAG_64BIT: u32 = 1 << 1;
