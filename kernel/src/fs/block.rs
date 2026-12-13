//! The block-device seam for on-disk filesystems.
//!
//! A filesystem written against [`BlockDevice`] runs unchanged on [`RamDisk`]
//! / [`CrashDisk`] (in `tools/host-tests` and Miri) and on `virtio-blk`.

use super::errno::{Errno, FsResult};
use super::lock::{Mutex, SleepMutex};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static NEXT_DEVICE_ID: AtomicU64 = AtomicU64::new(1);

/// Allocate a unique runtime identifier for a block device instance.
pub fn new_device_id() -> u64 {
    NEXT_DEVICE_ID.fetch_add(1, Ordering::Relaxed)
}

pub trait BlockDevice: Send + Sync {
    /// Stable identifier unique to this device instance (used as cache key).
    fn device_id(&self) -> u64;

    /// Native logical block size in bytes (power of two, >= 512).
    fn block_size(&self) -> usize;

    /// Total number of logical blocks on the device.
    fn block_count(&self) -> u64;

    /// Whether the underlying device rejects writes.
    fn is_read_only(&self) -> bool {
        false
    }

    /// Read `buf.len() / block_size` contiguous blocks starting at `start_block`.
    fn read_blocks(&self, start_block: u64, buf: &mut [u8]) -> FsResult<()>;

    /// Write `buf.len() / block_size` contiguous blocks starting at `start_block`.
    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> FsResult<()>;

    /// Scatter-gather read of contiguous blocks into distinct block-sized slices.
    /// Each slice in `bufs` must be an exact non-zero multiple of `block_size`.
    fn read_blocks_vec(&self, start_block: u64, bufs: &mut [&mut [u8]]) -> FsResult<()> {
        let bs = self.block_size();
        let mut cursor = start_block;
        for buf in bufs.iter_mut() {
            if buf.is_empty() || !buf.len().is_multiple_of(bs) {
                return Err(Errno::EINVAL);
            }
            self.read_blocks(cursor, buf)?;
            cursor = cursor
                .checked_add((buf.len() / bs) as u64)
                .ok_or(Errno::EIO)?;
        }
        Ok(())
    }

    /// Scatter-gather write of contiguous blocks from distinct block-sized slices.
    /// Each slice in `bufs` must be an exact non-zero multiple of `block_size`.
    fn write_blocks_vec(&self, start_block: u64, bufs: &[&[u8]]) -> FsResult<()> {
        let bs = self.block_size();
        let mut cursor = start_block;
        for buf in bufs {
            if buf.is_empty() || !buf.len().is_multiple_of(bs) {
                return Err(Errno::EINVAL);
            }
            self.write_blocks(cursor, buf)?;
            cursor = cursor
                .checked_add((buf.len() / bs) as u64)
                .ok_or(Errno::EIO)?;
        }
        Ok(())
    }

    /// Durability barrier: ensure all prior writes have reached stable storage.
    fn flush(&self) -> FsResult<()> {
        Ok(())
    }

    /// Read a single block `index` into `buf` (must be exactly `block_size()`).
    fn read_block(&self, index: u64, buf: &mut [u8]) -> FsResult<()> {
        if buf.len() != self.block_size() {
            return Err(Errno::EINVAL);
        }
        self.read_blocks(index, buf)
    }

    /// Write a single block `buf` (must be exactly `block_size()`) to `index`.
    fn write_block(&self, index: u64, buf: &[u8]) -> FsResult<()> {
        if buf.len() != self.block_size() {
            return Err(Errno::EINVAL);
        }
        self.write_blocks(index, buf)
    }

    /// Total capacity in bytes.
    fn capacity_bytes(&self) -> u64 {
        self.block_count().saturating_mul(self.block_size() as u64)
    }
}

/// Validate a contiguous multi-block range against device geometry and return
/// the byte range `start..end` (for in-memory devices).
fn checked_byte_range(
    block_size: usize,
    total_blocks: u64,
    start_block: u64,
    byte_len: usize,
) -> FsResult<core::ops::Range<usize>> {
    if byte_len == 0 || !byte_len.is_multiple_of(block_size) {
        return Err(Errno::EINVAL);
    }
    let count = (byte_len / block_size) as u64;
    let end_block = start_block.checked_add(count).ok_or(Errno::EIO)?;
    if end_block > total_blocks {
        return Err(Errno::EIO);
    }
    let start = usize::try_from(start_block)
        .ok()
        .and_then(|s| s.checked_mul(block_size))
        .ok_or(Errno::EIO)?;
    let end = start.checked_add(byte_len).ok_or(Errno::EIO)?;
    Ok(start..end)
}

/// A block device backed by memory.
pub struct RamDisk {
    id: u64,
    block_size: usize,
    blocks: u64,
    read_only: AtomicBool,
    data: Mutex<Vec<u8>>,
}

impl RamDisk {
    /// A zero-filled disk. `block_size` must be a power of two of at least
    /// 512 bytes.
    pub fn new(block_size: usize, blocks: u64) -> FsResult<Self> {
        if block_size < 512 || !block_size.is_power_of_two() {
            return Err(Errno::EINVAL);
        }
        let bytes = usize::try_from(blocks)
            .ok()
            .and_then(|blocks| blocks.checked_mul(block_size))
            .ok_or(Errno::EINVAL)?;
        Ok(Self {
            id: new_device_id(),
            block_size,
            blocks,
            read_only: AtomicBool::new(false),
            data: Mutex::new(vec![0; bytes]),
        })
    }

    /// Wrap an existing byte image (e.g., created with `mkfs.ext2`).
    pub fn from_bytes(block_size: usize, data: Vec<u8>) -> FsResult<Self> {
        if block_size < 512
            || !block_size.is_power_of_two()
            || data.is_empty()
            || !data.len().is_multiple_of(block_size)
        {
            return Err(Errno::EINVAL);
        }
        let blocks = (data.len() / block_size) as u64;
        Ok(Self {
            id: new_device_id(),
            block_size,
            blocks,
            read_only: AtomicBool::new(false),
            data: Mutex::new(data),
        })
    }

    pub fn set_read_only(&self, read_only: bool) {
        self.read_only.store(read_only, Ordering::Release);
    }

    /// Clone the current raw disk image bytes (for host verification such as `e2fsck`).
    pub fn bytes_snapshot(&self) -> Vec<u8> {
        self.data.lock().clone()
    }
}

impl BlockDevice for RamDisk {
    fn device_id(&self) -> u64 {
        self.id
    }

    fn block_size(&self) -> usize {
        self.block_size
    }

    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn is_read_only(&self) -> bool {
        self.read_only.load(Ordering::Acquire)
    }

    fn read_blocks(&self, start_block: u64, buf: &mut [u8]) -> FsResult<()> {
        let range = checked_byte_range(self.block_size, self.blocks, start_block, buf.len())?;
        buf.copy_from_slice(&self.data.lock()[range]);
        Ok(())
    }

    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> FsResult<()> {
        if self.is_read_only() {
            return Err(Errno::EROFS);
        }
        let range = checked_byte_range(self.block_size, self.blocks, start_block, buf.len())?;
        self.data.lock()[range].copy_from_slice(buf);
        Ok(())
    }

    fn read_blocks_vec(&self, start_block: u64, bufs: &mut [&mut [u8]]) -> FsResult<()> {
        let total: usize = bufs.iter().map(|b| b.len()).sum();
        if total == 0
            || bufs
                .iter()
                .any(|b| b.is_empty() || !b.len().is_multiple_of(self.block_size))
        {
            return Err(Errno::EINVAL);
        }
        let range = checked_byte_range(self.block_size, self.blocks, start_block, total)?;
        let data = self.data.lock();
        let mut off = range.start;
        for buf in bufs.iter_mut() {
            buf.copy_from_slice(&data[off..off + buf.len()]);
            off += buf.len();
        }
        Ok(())
    }

    fn write_blocks_vec(&self, start_block: u64, bufs: &[&[u8]]) -> FsResult<()> {
        if self.is_read_only() {
            return Err(Errno::EROFS);
        }
        let total: usize = bufs.iter().map(|b| b.len()).sum();
        if total == 0
            || bufs
                .iter()
                .any(|b| b.is_empty() || !b.len().is_multiple_of(self.block_size))
        {
            return Err(Errno::EINVAL);
        }
        let range = checked_byte_range(self.block_size, self.blocks, start_block, total)?;
        let mut data = self.data.lock();
        let mut off = range.start;
        for buf in bufs {
            data[off..off + buf.len()].copy_from_slice(buf);
            off += buf.len();
        }
        Ok(())
    }
}

/// A crash-simulating, instrumentation-capable in-memory block device for host tests.
///
/// Writes go into `volatile` storage until [`Self::flush`] commits them to
/// `durable`. Calling [`Self::simulate_crash`] discards all unflushed writes.
pub struct CrashDisk {
    id: u64,
    block_size: usize,
    blocks: u64,
    inner: Mutex<CrashDiskState>,
}

struct CrashDiskState {
    durable: Vec<u8>,
    volatile: Vec<u8>,
    read_ops: u64,
    write_ops: u64,
    flush_ops: u64,
    fail_writes: bool,
}

impl CrashDisk {
    pub fn new(block_size: usize, blocks: u64) -> FsResult<Self> {
        if block_size < 512 || !block_size.is_power_of_two() {
            return Err(Errno::EINVAL);
        }
        let bytes = usize::try_from(blocks)
            .ok()
            .and_then(|b| b.checked_mul(block_size))
            .ok_or(Errno::EINVAL)?;
        Ok(Self {
            id: new_device_id(),
            block_size,
            blocks,
            inner: Mutex::new(CrashDiskState {
                durable: vec![0; bytes],
                volatile: vec![0; bytes],
                read_ops: 0,
                write_ops: 0,
                flush_ops: 0,
                fail_writes: false,
            }),
        })
    }

    pub fn from_bytes(block_size: usize, data: Vec<u8>) -> FsResult<Self> {
        if block_size < 512
            || !block_size.is_power_of_two()
            || data.is_empty()
            || !data.len().is_multiple_of(block_size)
        {
            return Err(Errno::EINVAL);
        }
        let blocks = (data.len() / block_size) as u64;
        Ok(Self {
            id: new_device_id(),
            block_size,
            blocks,
            inner: Mutex::new(CrashDiskState {
                durable: data.clone(),
                volatile: data,
                read_ops: 0,
                write_ops: 0,
                flush_ops: 0,
                fail_writes: false,
            }),
        })
    }

    /// Discard all writes since the last [`BlockDevice::flush`].
    pub fn simulate_crash(&self) {
        let mut s = self.inner.lock();
        let durable = s.durable.clone();
        s.volatile.copy_from_slice(&durable);
    }

    pub fn set_fail_writes(&self, fail: bool) {
        self.inner.lock().fail_writes = fail;
    }

    pub fn stats(&self) -> (u64, u64, u64) {
        let s = self.inner.lock();
        (s.read_ops, s.write_ops, s.flush_ops)
    }

    pub fn durable_snapshot(&self) -> Vec<u8> {
        self.inner.lock().durable.clone()
    }
}

impl BlockDevice for CrashDisk {
    fn device_id(&self) -> u64 {
        self.id
    }

    fn block_size(&self) -> usize {
        self.block_size
    }

    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn read_blocks(&self, start_block: u64, buf: &mut [u8]) -> FsResult<()> {
        let range = checked_byte_range(self.block_size, self.blocks, start_block, buf.len())?;
        let mut s = self.inner.lock();
        s.read_ops += 1;
        buf.copy_from_slice(&s.volatile[range]);
        Ok(())
    }

    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> FsResult<()> {
        let range = checked_byte_range(self.block_size, self.blocks, start_block, buf.len())?;
        let mut s = self.inner.lock();
        if s.fail_writes {
            return Err(Errno::EIO);
        }
        s.write_ops += 1;
        s.volatile[range].copy_from_slice(buf);
        Ok(())
    }

    fn read_blocks_vec(&self, start_block: u64, bufs: &mut [&mut [u8]]) -> FsResult<()> {
        let total: usize = bufs.iter().map(|b| b.len()).sum();
        if total == 0
            || bufs
                .iter()
                .any(|b| b.is_empty() || !b.len().is_multiple_of(self.block_size))
        {
            return Err(Errno::EINVAL);
        }
        let range = checked_byte_range(self.block_size, self.blocks, start_block, total)?;
        let mut s = self.inner.lock();
        s.read_ops += 1;
        let mut off = range.start;
        for buf in bufs.iter_mut() {
            buf.copy_from_slice(&s.volatile[off..off + buf.len()]);
            off += buf.len();
        }
        Ok(())
    }

    fn write_blocks_vec(&self, start_block: u64, bufs: &[&[u8]]) -> FsResult<()> {
        let total: usize = bufs.iter().map(|b| b.len()).sum();
        if total == 0
            || bufs
                .iter()
                .any(|b| b.is_empty() || !b.len().is_multiple_of(self.block_size))
        {
            return Err(Errno::EINVAL);
        }
        let range = checked_byte_range(self.block_size, self.blocks, start_block, total)?;
        let mut s = self.inner.lock();
        if s.fail_writes {
            return Err(Errno::EIO);
        }
        s.write_ops += 1;
        let mut off = range.start;
        for buf in bufs {
            s.volatile[off..off + buf.len()].copy_from_slice(buf);
            off += buf.len();
        }
        Ok(())
    }

    fn flush(&self) -> FsResult<()> {
        let mut s = self.inner.lock();
        if s.fail_writes {
            return Err(Errno::EIO);
        }
        s.flush_ops += 1;
        let volatile = s.volatile.clone();
        s.durable.copy_from_slice(&volatile);
        Ok(())
    }
}

/// A contiguous slice of an underlying [`BlockDevice`] (e.g. a GPT partition).
pub struct PartitionDevice {
    id: u64,
    parent: Arc<dyn BlockDevice>,
    start_block: u64,
    block_count: u64,
}

impl PartitionDevice {
    pub fn new(parent: Arc<dyn BlockDevice>, start_block: u64, block_count: u64) -> FsResult<Self> {
        let end = start_block.checked_add(block_count).ok_or(Errno::EINVAL)?;
        if block_count == 0 || end > parent.block_count() {
            return Err(Errno::EINVAL);
        }
        Ok(Self {
            id: new_device_id(),
            parent,
            start_block,
            block_count,
        })
    }

    fn translate(&self, start: u64, byte_len: usize) -> FsResult<u64> {
        let bs = self.parent.block_size();
        if byte_len == 0 || !byte_len.is_multiple_of(bs) {
            return Err(Errno::EINVAL);
        }
        let blocks = (byte_len / bs) as u64;
        let end = start.checked_add(blocks).ok_or(Errno::EIO)?;
        if end > self.block_count {
            return Err(Errno::EIO);
        }
        self.start_block.checked_add(start).ok_or(Errno::EIO)
    }
}

impl BlockDevice for PartitionDevice {
    fn device_id(&self) -> u64 {
        self.id
    }

    fn block_size(&self) -> usize {
        self.parent.block_size()
    }

    fn block_count(&self) -> u64 {
        self.block_count
    }

    fn is_read_only(&self) -> bool {
        self.parent.is_read_only()
    }

    fn read_blocks(&self, start_block: u64, buf: &mut [u8]) -> FsResult<()> {
        let phys = self.translate(start_block, buf.len())?;
        self.parent.read_blocks(phys, buf)
    }

    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> FsResult<()> {
        let phys = self.translate(start_block, buf.len())?;
        self.parent.write_blocks(phys, buf)
    }

    fn read_blocks_vec(&self, start_block: u64, bufs: &mut [&mut [u8]]) -> FsResult<()> {
        let total: usize = bufs.iter().map(|b| b.len()).sum();
        let phys = self.translate(start_block, total)?;
        self.parent.read_blocks_vec(phys, bufs)
    }

    fn write_blocks_vec(&self, start_block: u64, bufs: &[&[u8]]) -> FsResult<()> {
        let total: usize = bufs.iter().map(|b| b.len()).sum();
        let phys = self.translate(start_block, total)?;
        self.parent.write_blocks_vec(phys, bufs)
    }

    fn flush(&self) -> FsResult<()> {
        self.parent.flush()
    }
}

/// A parsed GUID Partition Table (GPT) entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GptPartition {
    /// 1-based partition index (`vda1`, `vda2`, ...).
    pub index: u32,
    pub type_guid: [u8; 16],
    pub unique_guid: [u8; 16],
    pub first_lba: u64,
    pub last_lba: u64,
    pub attributes: u64,
}

impl GptPartition {
    pub fn block_count(&self) -> u64 {
        self.last_lba - self.first_lba + 1
    }
}

/// IEEE 802.3 CRC32 (standard GPT checksum).
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Parse a primary GPT header at LBA 1 on `device`.
///
/// Returns `Ok(Vec::new())` if the disk has no GPT signature (`"EFI PART"`).
/// Returns `Err(Errno::EINVAL)` if a GPT signature is present but the header
/// or partition array fails CRC32 or bounds validation.
pub fn parse_gpt(device: &dyn BlockDevice) -> FsResult<Vec<GptPartition>> {
    let bs = device.block_size();
    if bs < 512 || device.block_count() < 4 {
        return Ok(Vec::new());
    }
    let mut header = vec![0u8; bs];
    device.read_block(1, &mut header)?;
    if &header[0..8] != b"EFI PART" {
        return Ok(Vec::new());
    }
    let header_size = u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize;
    if header_size < 92 || header_size > bs {
        return Err(Errno::EINVAL);
    }
    let stored_crc = u32::from_le_bytes(header[16..20].try_into().unwrap());
    let mut header_copy = header[..header_size].to_vec();
    header_copy[16..20].fill(0);
    if crc32(&header_copy) != stored_crc {
        return Err(Errno::EINVAL);
    }

    let my_lba = u64::from_le_bytes(header[24..32].try_into().unwrap());
    let first_usable = u64::from_le_bytes(header[40..48].try_into().unwrap());
    let last_usable = u64::from_le_bytes(header[48..56].try_into().unwrap());
    let entries_lba = u64::from_le_bytes(header[72..80].try_into().unwrap());
    let num_entries = u32::from_le_bytes(header[80..84].try_into().unwrap());
    let entry_size = u32::from_le_bytes(header[84..88].try_into().unwrap());
    let entries_crc = u32::from_le_bytes(header[88..92].try_into().unwrap());

    if my_lba != 1
        || first_usable > last_usable
        || last_usable >= device.block_count()
        || entry_size < 128
        || !entry_size.is_power_of_two()
        || num_entries == 0
        || num_entries > 1024
    {
        return Err(Errno::EINVAL);
    }

    let array_bytes = (num_entries as usize)
        .checked_mul(entry_size as usize)
        .ok_or(Errno::EINVAL)?;
    let array_blocks = array_bytes.div_ceil(bs) as u64;
    if entries_lba
        .checked_add(array_blocks)
        .is_none_or(|end| end > device.block_count())
    {
        return Err(Errno::EINVAL);
    }

    let mut raw = vec![0u8; (array_blocks as usize) * bs];
    device.read_blocks(entries_lba, &mut raw)?;
    if crc32(&raw[..array_bytes]) != entries_crc {
        return Err(Errno::EINVAL);
    }

    let mut partitions = Vec::new();
    for i in 0..num_entries as usize {
        let off = i * (entry_size as usize);
        let entry = &raw[off..off + 128];
        let type_guid: [u8; 16] = entry[0..16].try_into().unwrap();
        if type_guid == [0u8; 16] {
            continue;
        }
        let unique_guid: [u8; 16] = entry[16..32].try_into().unwrap();
        let first_lba = u64::from_le_bytes(entry[32..40].try_into().unwrap());
        let last_lba = u64::from_le_bytes(entry[40..48].try_into().unwrap());
        let attributes = u64::from_le_bytes(entry[48..56].try_into().unwrap());
        if first_lba < first_usable || last_lba > last_usable || first_lba > last_lba {
            return Err(Errno::EINVAL);
        }
        partitions.push(GptPartition {
            index: (i as u32) + 1,
            type_guid,
            unique_guid,
            first_lba,
            last_lba,
            attributes,
        });
    }
    Ok(partitions)
}

/// Global registry of kernel block devices (`/dev/vda`, `/dev/vda1`, ...).
static BLOCK_DEVICES: SleepMutex<Vec<(String, Arc<dyn BlockDevice>)>> = SleepMutex::new(Vec::new());

/// Register a block device under `name` (e.g. `"vda"`).
pub fn register_device(name: String, device: Arc<dyn BlockDevice>) -> FsResult<()> {
    let mut table = BLOCK_DEVICES.lock();
    if table.iter().any(|(existing, _)| *existing == name) {
        return Err(Errno::EEXIST);
    }
    table.push((name, device));
    Ok(())
}

/// Look up a registered block device by short name (e.g. `"vda"` or `"vda1"`).
pub fn find_device(name: &str) -> Option<Arc<dyn BlockDevice>> {
    BLOCK_DEVICES
        .lock()
        .iter()
        .find(|(existing, _)| existing == name)
        .map(|(_, dev)| dev.clone())
}

/// Snapshot of all registered `(name, device)` pairs.
pub fn registered_devices() -> Vec<(String, Arc<dyn BlockDevice>)> {
    BLOCK_DEVICES.lock().clone()
}
