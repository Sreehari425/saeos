//! SaeOS display ioctl records. All integers on the wire are little-endian.

const fn ioctl(direction: u64, number: u64, size: usize) -> u64 {
    (direction << 30) | ((size as u64) << 16) | (b'G' as u64) << 8 | number
}

pub const VT_ACQUIRE: u64 = ioctl(0, 0x30, 0);
pub const VT_OPEN_GPU: u64 = ioctl(0, 0x31, 0);

pub const OUTPUT_SIZE: usize = 64;
pub const MODE_SIZE: usize = 20;
pub const BUFFER_SIZE: usize = 40;
pub const COMMIT_SIZE: usize = 24;
pub const EVENT_SIZE: usize = 16;
pub const GET_OUTPUT: u64 = ioctl(2, 0, OUTPUT_SIZE);
pub const GET_MODE: u64 = ioctl(3, 1, MODE_SIZE);
pub const ACQUIRE: u64 = ioctl(0, 2, 0);
pub const RELEASE: u64 = ioctl(0, 3, 0);
pub const ALLOCATE: u64 = ioctl(1, 4, 4);
pub const GET_BUFFER: u64 = ioctl(3, 5, BUFFER_SIZE);
pub const DESTROY: u64 = ioctl(1, 6, 4);
pub const COMMIT: u64 = ioctl(1, 7, COMMIT_SIZE);

pub const GPU_MAX_OUTPUTS: usize = 16;
pub const GPU_INFO_SIZE: usize = 64;
pub const GPU_OUTPUT_SIZE: usize = 8 + OUTPUT_SIZE;
pub const GPU_MODE_SIZE: usize = 4 + MODE_SIZE;
pub const GPU_BUFFER_SIZE: usize = 8 + BUFFER_SIZE;
pub const GPU_ENTRY_SIZE: usize = 16;
pub const GPU_COMMIT_SIZE: usize = 16 + GPU_MAX_OUTPUTS * GPU_ENTRY_SIZE;
pub const GPU_EVENT_SIZE: usize = GPU_COMMIT_SIZE;
pub const GPU_INFO: u64 = ioctl(2, 0x10, GPU_INFO_SIZE);
pub const GPU_OUTPUT: u64 = ioctl(3, 0x11, GPU_OUTPUT_SIZE);
pub const GPU_MODE: u64 = ioctl(3, 0x12, GPU_MODE_SIZE);
pub const GPU_CLAIM: u64 = ioctl(1, 0x13, 4);
pub const GPU_ALLOCATE: u64 = ioctl(1, 0x14, 8);
pub const GPU_BUFFER: u64 = ioctl(3, 0x15, GPU_BUFFER_SIZE);
pub const GPU_COMMIT: u64 = ioctl(1, 0x16, GPU_COMMIT_SIZE);
pub const GPU_SUBMIT_ENTRY_SIZE: usize = 32;
pub const GPU_SUBMIT_SIZE: usize = 24 + GPU_MAX_OUTPUTS * GPU_SUBMIT_ENTRY_SIZE;
pub const GPU_RESULT_SIZE: usize = 24 + GPU_MAX_OUTPUTS * GPU_ENTRY_SIZE;
pub const GPU_SUBMIT: u64 = ioctl(1, 0x17, GPU_SUBMIT_SIZE);
pub const GPU_RESULT: u64 = ioctl(2, 0x18, GPU_RESULT_SIZE);
pub const GPU_TOPOLOGY_SIZE: usize = 8 + GPU_MAX_OUTPUTS * GPU_ENTRY_SIZE;
pub const GPU_TOPOLOGY: u64 = ioctl(2, 0x19, GPU_TOPOLOGY_SIZE);
pub const GPU_HOST_MODE: u32 = u32::MAX;
pub const OUTPUT_CONNECTED: u32 = 1;
pub const OUTPUT_ENABLED: u32 = 2;
pub const GPU_ASYNC_DEPTH: usize = 4;
pub const UPDATE_DAMAGE: u32 = 1;
pub const UPDATE_DISABLE: u32 = 2;

pub const GPU_ABI_VERSION: u32 = 1;

#[path = "display_public.rs"]
mod display_public;
pub use display_public::{ABI_VERSION, FORMAT_BGRX8888, FORMAT_RGBX8888};
pub const CAP_MODESET: u32 = 1;
pub const CAP_CONSOLE: u32 = 2;
pub const CAP_VIRGL: u32 = 4;
pub const CAP_FAILED: u32 = 8;
pub const CAP_ASYNC: u32 = 16;
pub const PCI_ABSENT: u32 = u32::MAX;
pub const COMMIT_TEST_ONLY: u32 = 1;

pub fn word(record: &[u8], index: usize) -> u32 {
    let start = index * 4;
    u32::from_le_bytes(record[start..start + 4].try_into().unwrap())
}

pub fn set_words(record: &mut [u8], words: &[u32]) {
    for (chunk, word) in record.as_chunks_mut::<4>().0.iter_mut().zip(words) {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
}

pub fn wide(record: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(record[offset..offset + 8].try_into().unwrap())
}

pub fn set_wide(record: &mut [u8], offset: usize, value: u64) {
    record[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}
