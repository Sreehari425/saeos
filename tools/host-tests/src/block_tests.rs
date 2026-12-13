use crate::fs::block::{BlockDevice, CrashDisk, PartitionDevice, RamDisk, crc32, parse_gpt};
use crate::fs::ramfs::RamFs;
use crate::fs::vfs::Vfs;
use crate::fs::{Errno, FileTable, InodeKind, OpenFlags};
use alloc::sync::Arc;

#[test]
fn ramdisk_multiblock_and_scatter_gather() {
    let disk = RamDisk::new(512, 16).unwrap();
    let mut w = [0u8; 1536];
    for (i, b) in w.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    disk.write_blocks(2, &w).unwrap();

    let mut b0 = [0u8; 512];
    let mut b1 = [0u8; 512];
    let mut b2 = [0u8; 512];
    disk.read_blocks_vec(2, &mut [&mut b0, &mut b1, &mut b2])
        .unwrap();
    assert_eq!(&b0[..], &w[0..512]);
    assert_eq!(&b1[..], &w[512..1024]);
    assert_eq!(&b2[..], &w[1024..1536]);

    // Write via scatter-gather and verify via contiguous read.
    let s0 = [0xAAu8; 512];
    let s1 = [0x55u8; 512];
    disk.write_blocks_vec(10, &[&s0, &s1]).unwrap();
    let mut out = [0u8; 1024];
    disk.read_blocks(10, &mut out).unwrap();
    assert_eq!(&out[..512], &s0[..]);
    assert_eq!(&out[512..], &s1[..]);

    // Bounds & alignment errors.
    assert_eq!(disk.read_blocks(15, &mut out), Err(Errno::EIO));
    assert_eq!(disk.read_blocks(0, &mut [0u8; 100]), Err(Errno::EINVAL));
    disk.set_read_only(true);
    assert_eq!(disk.write_block(0, &s0), Err(Errno::EROFS));
}

#[test]
fn crash_disk_durability_and_error_injection() {
    let disk = CrashDisk::new(512, 8).unwrap();
    let a = [0x11u8; 512];
    let b = [0x22u8; 512];

    disk.write_block(1, &a).unwrap();
    disk.flush().unwrap();
    disk.write_block(2, &b).unwrap();

    // Before crash, both are visible.
    let mut buf = [0u8; 512];
    disk.read_block(2, &mut buf).unwrap();
    assert_eq!(buf, b);

    // Crash discards unflushed block 2, preserves flushed block 1.
    disk.simulate_crash();
    disk.read_block(1, &mut buf).unwrap();
    assert_eq!(buf, a);
    disk.read_block(2, &mut buf).unwrap();
    assert_eq!(buf, [0u8; 512]);

    disk.set_fail_writes(true);
    assert_eq!(disk.write_block(3, &b), Err(Errno::EIO));
    assert_eq!(disk.flush(), Err(Errno::EIO));
}

#[test]
fn partition_device_translates_and_clamps() {
    let parent = Arc::new(RamDisk::new(512, 32).unwrap());
    let part = PartitionDevice::new(parent.clone(), 8, 4).unwrap();
    let payload = [0x77u8; 1024];
    part.write_blocks(1, &payload).unwrap();

    // Must land at parent blocks 9..11.
    let mut check = [0u8; 1024];
    parent.read_blocks(9, &mut check).unwrap();
    assert_eq!(check, payload);

    // Out of partition bounds fails even though parent has more blocks.
    assert_eq!(part.read_blocks(3, &mut check), Err(Errno::EIO));
    assert!(PartitionDevice::new(parent, 30, 4).is_err());
}

fn build_gpt_disk(total_blocks: u64, parts: &[(u64, u64)]) -> RamDisk {
    let disk = RamDisk::new(512, total_blocks).unwrap();
    let mut entries = vec![0u8; 128 * 128]; // 128 entries * 128 bytes = 32 sectors (LBA 2..34)
    for (i, &(first, last)) in parts.iter().enumerate() {
        let off = i * 128;
        // Non-zero Linux filesystem type GUID.
        entries[off..off + 16].copy_from_slice(&[
            0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47,
            0x7D, 0xE4,
        ]);
        entries[off + 16] = (i + 1) as u8;
        entries[off + 32..off + 40].copy_from_slice(&first.to_le_bytes());
        entries[off + 40..off + 48].copy_from_slice(&last.to_le_bytes());
    }
    let entries_crc = crc32(&entries);
    disk.write_blocks(2, &entries).unwrap();

    let mut header = [0u8; 512];
    header[0..8].copy_from_slice(b"EFI PART");
    header[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    header[12..16].copy_from_slice(&92u32.to_le_bytes());
    header[24..32].copy_from_slice(&1u64.to_le_bytes()); // my_lba
    header[32..40].copy_from_slice(&(total_blocks - 1).to_le_bytes()); // alternate_lba
    header[40..48].copy_from_slice(&34u64.to_le_bytes()); // first_usable
    header[48..56].copy_from_slice(&(total_blocks - 34).to_le_bytes()); // last_usable
    header[72..80].copy_from_slice(&2u64.to_le_bytes()); // entries_lba
    header[80..84].copy_from_slice(&128u32.to_le_bytes()); // num_entries
    header[84..88].copy_from_slice(&128u32.to_le_bytes()); // entry_size
    header[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    let header_crc = crc32(&header[..92]);
    header[16..20].copy_from_slice(&header_crc.to_le_bytes());
    disk.write_block(1, &header).unwrap();
    disk
}

#[test]
fn gpt_parser_valid_and_corrupted() {
    // Non-GPT disk returns empty.
    let blank = RamDisk::new(512, 128).unwrap();
    assert!(parse_gpt(&blank).unwrap().is_empty());

    // Valid GPT with 2 partitions.
    let disk = build_gpt_disk(256, &[(40, 100), (101, 200)]);
    let parsed = parse_gpt(&disk).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].index, 1);
    assert_eq!((parsed[0].first_lba, parsed[0].last_lba), (40, 100));
    assert_eq!(parsed[1].index, 2);
    assert_eq!((parsed[1].first_lba, parsed[1].last_lba), (101, 200));

    // Corrupt a byte in the partition array -> EINVAL.
    let mut sector = [0u8; 512];
    disk.read_block(2, &mut sector).unwrap();
    sector[5] ^= 0xff;
    disk.write_block(2, &sector).unwrap();
    assert_eq!(parse_gpt(&disk), Err(Errno::EINVAL));

    // Corrupt header CRC -> EINVAL.
    let disk2 = build_gpt_disk(256, &[(40, 100)]);
    disk2.read_block(1, &mut sector).unwrap();
    sector[16] ^= 0x01;
    disk2.write_block(1, &sector).unwrap();
    assert_eq!(parse_gpt(&disk2), Err(Errno::EINVAL));
}

#[test]
fn vfs_symlinks_and_unmount() {
    let vfs = Vfs::new();
    let files = FileTable::new();
    vfs.mount("/", RamFs::new()).unwrap();
    vfs.mkdir("/dir").unwrap();
    let fd = vfs
        .open(
            &files,
            "/dir/target.txt",
            OpenFlags::READ_WRITE | OpenFlags::CREATE,
        )
        .unwrap();
    vfs.write(&files, fd, b"hello").unwrap();
    vfs.close(&files, fd).unwrap();

    // Relative and absolute symlinks.
    vfs.symlink("target.txt", "/dir/rel").unwrap();
    vfs.symlink("/dir/rel", "/abs").unwrap();
    assert_eq!(vfs.readlink("/dir/rel").unwrap(), "target.txt");
    assert_eq!(vfs.lstat("/abs").unwrap().kind, InodeKind::Symlink);
    assert_eq!(vfs.stat("/abs").unwrap().kind, InodeKind::File);
    assert_eq!(vfs.stat("/abs").unwrap().size, 5);

    // Symlink loop returns ELOOP.
    vfs.symlink("/loop_b", "/loop_a").unwrap();
    vfs.symlink("/loop_a", "/loop_b").unwrap();
    assert_eq!(vfs.stat("/loop_a"), Err(Errno::ELOOP));
    assert_eq!(vfs.lstat("/loop_a").unwrap().kind, InodeKind::Symlink);

    // Mount & unmount.
    vfs.mkdir("/mnt").unwrap();
    vfs.mount("/mnt", RamFs::new()).unwrap();
    assert_eq!(vfs.unmount("/"), Err(Errno::EBUSY));
    vfs.sync_all().unwrap();
    vfs.unmount("/mnt").unwrap();
    assert_eq!(vfs.unmount("/mnt"), Err(Errno::EINVAL));
}
