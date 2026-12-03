//! SaeOS display ioctl records. All integers on the wire are little-endian.

const fn ioctl(direction: u64, number: u64, size: usize) -> u64 {
    (direction << 30) | ((size as u64) << 16) | (b'G' as u64) << 8 | number
}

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

pub const ABI_VERSION: u32 = 1;
pub const CAP_MODESET: u32 = 1;
pub const CAP_CONSOLE: u32 = 2;
pub const CAP_VIRGL: u32 = 4;
pub const CAP_FAILED: u32 = 8;
pub const PCI_ABSENT: u32 = u32::MAX;
pub const FORMAT_BGRX8888: u32 = 1;
pub const FORMAT_RGBX8888: u32 = 2;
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
