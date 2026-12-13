use crate::fs::block::RamDisk;
use crate::fs::ext2::Ext2Fs;
use crate::fs::ext2::format::{
    EXT2_BLOCK_SIZE, EXT2_MAGIC, EXT2_ROOT_INO, EXT2_VALID_FS, FT_DIR, INCOMPAT_FILETYPE, S_IFDIR,
    write_u16, write_u32,
};
use crate::fs::ramfs::RamFs;
use crate::fs::vfs::Vfs;
use crate::fs::{Errno, FileTable, InodeKind, OpenFlags, Whence};
use alloc::sync::Arc;

/// Build a valid minimal 4 KiB-block EXT2 image in memory (usable under Miri).
fn make_minimal_ext2_image(total_blocks: u32) -> RamDisk {
    assert!(total_blocks >= 64);
    let inodes_per_group: u32 = 256;
    let inode_size: u16 = 128;
    let inode_table_blocks: u32 =
        (inodes_per_group * u32::from(inode_size)) / EXT2_BLOCK_SIZE as u32;
    let block_bitmap_blk: u32 = 2;
    let inode_bitmap_blk: u32 = 3;
    let inode_table_blk: u32 = 4;
    let root_dir_blk: u32 = inode_table_blk + inode_table_blocks;
    let first_free_blk: u32 = root_dir_blk + 1;
    let free_blocks = total_blocks - first_free_blk;
    let first_ino: u32 = 11;
    let free_inodes = inodes_per_group - (first_ino - 1);

    let mut img = vec![0u8; (total_blocks as usize) * EXT2_BLOCK_SIZE];

    // Superblock at byte offset 1024.
    let sb = &mut img[1024..2048];
    write_u32(sb, 0, inodes_per_group);
    write_u32(sb, 4, total_blocks);
    write_u32(sb, 8, 0);
    write_u32(sb, 12, free_blocks);
    write_u32(sb, 16, free_inodes);
    write_u32(sb, 20, 0); // s_first_data_block = 0 for 4K
    write_u32(sb, 24, 2); // s_log_block_size = 2 -> 4096
    write_u32(sb, 28, 2); // s_log_frag_size
    write_u32(sb, 32, total_blocks); // s_blocks_per_group
    write_u32(sb, 36, total_blocks); // s_frags_per_group
    write_u32(sb, 40, inodes_per_group);
    write_u16(sb, 56, EXT2_MAGIC);
    write_u16(sb, 58, EXT2_VALID_FS);
    write_u16(sb, 60, 1); // s_errors = continue
    write_u32(sb, 76, 1); // s_rev_level = 1
    write_u32(sb, 84, first_ino);
    write_u16(sb, 88, inode_size);
    write_u32(sb, 96, INCOMPAT_FILETYPE);

    // Block Group Descriptor 0 at block 1.
    let bg = &mut img[EXT2_BLOCK_SIZE..EXT2_BLOCK_SIZE + 32];
    write_u32(bg, 0, block_bitmap_blk);
    write_u32(bg, 4, inode_bitmap_blk);
    write_u32(bg, 8, inode_table_blk);
    write_u16(bg, 12, free_blocks as u16);
    write_u16(bg, 14, free_inodes as u16);
    write_u16(bg, 16, 1); // used_dirs_count = 1 (root)

    // Block bitmap: mark blocks 0..first_free_blk as used.
    let bbm = &mut img[(block_bitmap_blk as usize) * EXT2_BLOCK_SIZE..];
    for b in 0..first_free_blk {
        bbm[(b / 8) as usize] |= 1 << (b % 8);
    }

    // Inode bitmap: mark inodes 1..first_ino (indices 0..first_ino-1) as used.
    let ibm = &mut img[(inode_bitmap_blk as usize) * EXT2_BLOCK_SIZE..];
    for i in 0..(first_ino - 1) {
        ibm[(i / 8) as usize] |= 1 << (i % 8);
    }

    // Root inode (ino 2 -> index 1 in inode table).
    let root_off = (inode_table_blk as usize) * EXT2_BLOCK_SIZE + usize::from(inode_size);
    let ri = &mut img[root_off..root_off + 128];
    write_u16(ri, 0, S_IFDIR | 0o755);
    write_u32(ri, 4, EXT2_BLOCK_SIZE as u32);
    write_u16(ri, 26, 2); // links_count = 2
    write_u32(ri, 28, 8); // blocks_512 = 8
    write_u32(ri, 40, root_dir_blk);

    // Root directory block: "." and "..".
    let rd = &mut img[(root_dir_blk as usize) * EXT2_BLOCK_SIZE..];
    write_u32(rd, 0, EXT2_ROOT_INO);
    write_u16(rd, 4, 12);
    rd[6] = 1;
    rd[7] = FT_DIR;
    rd[8] = b'.';
    write_u32(rd, 12, EXT2_ROOT_INO);
    write_u16(rd, 16, (EXT2_BLOCK_SIZE - 12) as u16);
    rd[18] = 2;
    rd[19] = FT_DIR;
    rd[20] = b'.';
    rd[21] = b'.';

    RamDisk::from_bytes(512, img).unwrap()
}

#[test]
fn ext2_crud_symlinks_hardlinks_rename_and_remount() {
    let disk = Arc::new(make_minimal_ext2_image(256));

    // Mount 1: create files, dirs, symlinks, hardlinks, sparse writes, rename, truncate.
    {
        let vfs = Vfs::new();
        let files = FileTable::new();
        vfs.mount("/", RamFs::new()).unwrap();
        vfs.mkdir("/mnt").unwrap();
        let fs = Ext2Fs::mount(disk.clone(), false).unwrap();
        vfs.mount("/mnt", fs).unwrap();

        vfs.mkdir("/mnt/src").unwrap();
        vfs.mkdir("/mnt/dst").unwrap();

        // Write a file spanning >12 direct blocks (exercises single-indirect!).
        let fd = vfs
            .open(
                &files,
                "/mnt/src/big.bin",
                OpenFlags::READ_WRITE | OpenFlags::CREATE,
            )
            .unwrap();
        let payload: Vec<u8> = (0..(20 * 4096 + 137)).map(|i| (i % 251) as u8).collect();
        let written = vfs.write(&files, fd, &payload).unwrap();
        assert_eq!(written, payload.len());
        vfs.lseek(&files, fd, 0, Whence::Set).unwrap();
        let mut readback = vec![0u8; payload.len()];
        assert_eq!(vfs.read(&files, fd, &mut readback).unwrap(), payload.len());
        assert_eq!(readback, payload);

        // Truncate down and verify.
        vfs.ftruncate(&files, fd, 5000).unwrap();
        assert_eq!(vfs.fstat(&files, fd).unwrap().size, 5000);
        vfs.close(&files, fd).unwrap();

        // Hardlink + unlink original -> data survives via hardlink.
        vfs.link("/mnt/src/big.bin", "/mnt/dst/hard.bin").unwrap();
        assert_eq!(vfs.stat("/mnt/dst/hard.bin").unwrap().nlink, 2);
        vfs.unlink("/mnt/src/big.bin").unwrap();
        assert_eq!(vfs.stat("/mnt/dst/hard.bin").unwrap().nlink, 1);

        // Inline symlink (<= 60 bytes) and block-backed symlink (> 60 bytes).
        vfs.symlink("hard.bin", "/mnt/dst/short_link").unwrap();
        let long_target = format!("/mnt/dst/{}", "a".repeat(80));
        vfs.symlink(&long_target, "/mnt/dst/long_link").unwrap();
        assert_eq!(vfs.readlink("/mnt/dst/short_link").unwrap(), "hard.bin");
        assert_eq!(vfs.readlink("/mnt/dst/long_link").unwrap(), long_target);
        assert_eq!(vfs.stat("/mnt/dst/short_link").unwrap().size, 5000);

        // Cross-directory atomic rename of a directory and a file.
        vfs.mkdir("/mnt/src/sub").unwrap();
        vfs.rename("/mnt/src/sub", "/mnt/dst/sub_moved").unwrap();
        assert_eq!(
            vfs.stat("/mnt/dst/sub_moved").unwrap().kind,
            InodeKind::Directory
        );

        // Open-unlinked file stays readable until closed.
        let fd2 = vfs
            .open(
                &files,
                "/mnt/ephemeral",
                OpenFlags::READ_WRITE | OpenFlags::CREATE,
            )
            .unwrap();
        vfs.write(&files, fd2, b"ephemeral-data").unwrap();
        vfs.unlink("/mnt/ephemeral").unwrap();
        assert_eq!(vfs.stat("/mnt/ephemeral"), Err(Errno::ENOENT));
        vfs.lseek(&files, fd2, 0, Whence::Set).unwrap();
        let mut eph = [0u8; 14];
        assert_eq!(vfs.read(&files, fd2, &mut eph).unwrap(), 14);
        assert_eq!(&eph, b"ephemeral-data");
        vfs.close(&files, fd2).unwrap();

        vfs.unmount("/mnt").unwrap();
    }

    // Mount 2: remount from the same RamDisk and verify everything persisted!
    {
        let vfs = Vfs::new();
        let files = FileTable::new();
        vfs.mount("/", RamFs::new()).unwrap();
        vfs.mkdir("/mnt").unwrap();
        let fs = Ext2Fs::mount(disk.clone(), false).unwrap();
        vfs.mount("/mnt", fs).unwrap();

        assert_eq!(vfs.stat("/mnt/dst/hard.bin").unwrap().size, 5000);
        assert_eq!(vfs.readlink("/mnt/dst/short_link").unwrap(), "hard.bin");
        assert_eq!(
            vfs.stat("/mnt/dst/sub_moved").unwrap().kind,
            InodeKind::Directory
        );
        assert_eq!(vfs.stat("/mnt/ephemeral"), Err(Errno::ENOENT));

        let fd = vfs
            .open(&files, "/mnt/dst/short_link", OpenFlags::READ)
            .unwrap();
        let mut check = vec![0u8; 5000];
        assert_eq!(vfs.read(&files, fd, &mut check).unwrap(), 5000);
        for (i, &b) in check.iter().enumerate() {
            assert_eq!(b, (i % 251) as u8);
        }
        vfs.close(&files, fd).unwrap();
        vfs.unmount("/mnt").unwrap();
    }
}

#[cfg(not(miri))]
#[test]
fn ext2_mkfs_torture_passes_e2fsck_clean() {
    use std::process::Command;

    let tmp_dir = std::env::temp_dir();
    let img_path = tmp_dir.join(format!("saeos-ext2-test-{}.img", std::process::id()));
    let _cleanup = DeferRemove(img_path.clone());

    // Create a 16 MiB raw image and format with real host mkfs.ext2 -b 4096.
    std::fs::write(&img_path, vec![0u8; 16 * 1024 * 1024]).unwrap();
    let mkfs = Command::new("mkfs.ext2")
        .args(["-F", "-b", "4096", "-q"])
        .arg(&img_path)
        .status()
        .expect("run mkfs.ext2");
    assert!(mkfs.success(), "mkfs.ext2 failed");

    let bytes = std::fs::read(&img_path).unwrap();
    let disk = Arc::new(RamDisk::from_bytes(512, bytes).unwrap());

    {
        let vfs = Vfs::new();
        let files = FileTable::new();
        vfs.mount("/", RamFs::new()).unwrap();
        vfs.mkdir("/mnt").unwrap();
        let fs = Ext2Fs::mount(disk.clone(), false).unwrap();
        vfs.mount("/mnt", fs).unwrap();

        // Create nested dirs, 120 files (triggers multi-block directories!),
        // symlinks, hardlinks, single + double indirect file (~4.5 MiB), renames, deletes.
        vfs.mkdir("/mnt/headers").unwrap();
        vfs.mkdir("/mnt/objs").unwrap();
        for i in 0..120u32 {
            let p = format!("/mnt/headers/header_{i:04}.h");
            let fd = vfs
                .open(&files, &p, OpenFlags::READ_WRITE | OpenFlags::CREATE)
                .unwrap();
            let content = format!("// header {i}\n#define VAL_{i} {i}\n");
            vfs.write(&files, fd, content.as_bytes()).unwrap();
            vfs.close(&files, fd).unwrap();
        }

        // Write a ~4.5 MiB file (>1036 blocks -> exercises double indirect blocks!).
        let fd = vfs
            .open(
                &files,
                "/mnt/objs/libllvm.a",
                OpenFlags::READ_WRITE | OpenFlags::CREATE,
            )
            .unwrap();
        let chunk = vec![0x5Au8; 64 * 1024];
        for _ in 0..72 {
            vfs.write(&files, fd, &chunk).unwrap();
        }
        vfs.fsync(&files, fd, false).unwrap();
        // Truncate back to 1.2 MiB to test freeing double-indirect trees cleanly.
        vfs.ftruncate(&files, fd, 1_200_000).unwrap();
        vfs.close(&files, fd).unwrap();

        // Delete half the headers, rename some, add symlinks & hardlinks.
        for i in (0..120u32).step_by(2) {
            vfs.unlink(&format!("/mnt/headers/header_{i:04}.h"))
                .unwrap();
        }
        vfs.rename("/mnt/headers/header_0001.h", "/mnt/objs/renamed.h")
            .unwrap();
        vfs.link("/mnt/objs/renamed.h", "/mnt/objs/hardlinked.h")
            .unwrap();
        vfs.symlink("renamed.h", "/mnt/objs/sym_short.h").unwrap();
        vfs.symlink(
            &format!("/mnt/objs/{}", "x".repeat(75)),
            "/mnt/objs/sym_long.h",
        )
        .unwrap();

        // Overwrite via atomic rename.
        let fd_tmp = vfs
            .open(
                &files,
                "/mnt/objs/new.tmp",
                OpenFlags::READ_WRITE | OpenFlags::CREATE,
            )
            .unwrap();
        vfs.write(&files, fd_tmp, b"replaced").unwrap();
        vfs.close(&files, fd_tmp).unwrap();
        vfs.rename("/mnt/objs/new.tmp", "/mnt/objs/renamed.h")
            .unwrap();

        // Move a directory across parents and rmdir another.
        vfs.mkdir("/mnt/headers/sub").unwrap();
        vfs.mkdir("/mnt/headers/empty_del").unwrap();
        vfs.rename("/mnt/headers/sub", "/mnt/objs/sub").unwrap();
        vfs.rmdir("/mnt/headers/empty_del").unwrap();

        vfs.unmount("/mnt").unwrap();
    }

    // Write modified image back out and run host `e2fsck -fn`!
    std::fs::write(&img_path, disk.bytes_snapshot()).unwrap();
    let fsck = Command::new("e2fsck")
        .args(["-f", "-n"])
        .arg(&img_path)
        .output()
        .expect("run e2fsck");
    assert!(
        fsck.status.success(),
        "e2fsck -fn reported errors!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&fsck.stdout),
        String::from_utf8_lossy(&fsck.stderr)
    );
}

#[test]
fn ext2_readahead_statfs_timestamps_and_nofollow() {
    use crate::fs::block::CrashDisk;
    use crate::fs::credentials::Credentials;

    let raw = make_minimal_ext2_image(256).bytes_snapshot();
    let disk = Arc::new(CrashDisk::from_bytes(512, raw).unwrap());
    let vfs = Vfs::new();
    let files = FileTable::new();
    vfs.mount("/", RamFs::new()).unwrap();
    vfs.mkdir("/mnt").unwrap();
    let fs = Ext2Fs::mount(disk.clone(), false).unwrap();
    vfs.mount("/mnt", fs).unwrap();

    // statfs reports EXT2 magic and non-zero blocks/inodes.
    let sfs = vfs.statfs("/mnt", &Credentials::ROOT).unwrap();
    assert_eq!(sfs.fs_type, 0xEF53);
    assert_eq!(sfs.bsize, 4096);
    assert_eq!(sfs.blocks, 256);
    assert!(sfs.bfree > 0 && sfs.ffree > 0);

    // O_NOFOLLOW & dangling-symlink O_CREAT | O_EXCL.
    vfs.symlink("nonexistent_target", "/mnt/dangling").unwrap();
    assert_eq!(
        vfs.open(
            &files,
            "/mnt/dangling",
            OpenFlags::READ_WRITE | OpenFlags::CREATE | OpenFlags::EXCL
        ),
        Err(Errno::EEXIST)
    );
    assert_eq!(
        vfs.open(
            &files,
            "/mnt/dangling",
            OpenFlags::READ | OpenFlags::NOFOLLOW
        ),
        Err(Errno::ELOOP)
    );

    // Timestamps via set_times_as.
    let fd = vfs
        .open(
            &files,
            "/mnt/seq.bin",
            OpenFlags::READ_WRITE | OpenFlags::CREATE,
        )
        .unwrap();
    let data = vec![0x42u8; 32 * 4096];
    vfs.write(&files, fd, &data).unwrap();
    vfs.close(&files, fd).unwrap();
    vfs.set_times_as(
        "/mnt/seq.bin",
        Some(1_700_000_123_000_000_000),
        Some(1_700_000_456_000_000_000),
        true,
        &Credentials::ROOT,
    )
    .unwrap();
    assert_eq!(
        vfs.stat("/mnt/seq.bin").unwrap().mtime_ns,
        1_700_000_456_000_000_000
    );

    // Remount on fresh cache and verify sequential read-ahead batches reads.
    vfs.unmount("/mnt").unwrap();
    let fs2 = Ext2Fs::mount(disk.clone(), false).unwrap();
    vfs.mount("/mnt", fs2).unwrap();
    let reads_before = disk.stats().0;
    let rfd = vfs.open(&files, "/mnt/seq.bin", OpenFlags::READ).unwrap();
    let mut buf = [0u8; 4096];
    for _ in 0..32 {
        assert_eq!(vfs.read(&files, rfd, &mut buf).unwrap(), 4096);
        assert!(buf.iter().all(|&b| b == 0x42));
    }
    vfs.close(&files, rfd).unwrap();
    let reads_after = disk.stats().0;
    // Without read-ahead, 32 pages would take >= 32 disk read ops; with read-ahead it takes far fewer!
    assert!(
        reads_after - reads_before < 16,
        "expected read-ahead coalescing, got {} disk reads for 32 pages",
        reads_after - reads_before
    );
    vfs.unmount("/mnt").unwrap();
}

#[cfg(not(miri))]
#[test]
fn ext2_large_dir_index_500_entries_e2fsck_clean() {
    use std::process::Command;

    let tmp_dir = std::env::temp_dir();
    let img_path = tmp_dir.join(format!("saeos-ext2-bigdir-{}.img", std::process::id()));
    let _cleanup = DeferRemove(img_path.clone());

    std::fs::write(&img_path, vec![0u8; 8 * 1024 * 1024]).unwrap();
    assert!(
        Command::new("mkfs.ext2")
            .args(["-F", "-b", "4096", "-q"])
            .arg(&img_path)
            .status()
            .unwrap()
            .success()
    );
    let disk = Arc::new(RamDisk::from_bytes(512, std::fs::read(&img_path).unwrap()).unwrap());
    {
        let vfs = Vfs::new();
        let files = FileTable::new();
        vfs.mount("/", RamFs::new()).unwrap();
        vfs.mkdir("/mnt").unwrap();
        vfs.mount("/mnt", Ext2Fs::mount(disk.clone(), false).unwrap())
            .unwrap();
        vfs.mkdir("/mnt/big").unwrap();
        for i in 0..500u32 {
            let p = format!("/mnt/big/llvm_header_file_{i:04}.h");
            let fd = vfs
                .open(&files, &p, OpenFlags::READ_WRITE | OpenFlags::CREATE)
                .unwrap();
            vfs.close(&files, fd).unwrap();
        }
        // Exercises multi-block dir_index lookups, removals, and renames.
        for i in (0..500u32).step_by(3) {
            vfs.unlink(&format!("/mnt/big/llvm_header_file_{i:04}.h"))
                .unwrap();
        }
        vfs.rename(
            "/mnt/big/llvm_header_file_0499.h",
            "/mnt/big/llvm_header_file_0000.h",
        )
        .unwrap();
        assert!(vfs.stat("/mnt/big/llvm_header_file_0000.h").is_ok());
        assert_eq!(
            vfs.stat("/mnt/big/llvm_header_file_0499.h"),
            Err(Errno::ENOENT)
        );
        vfs.unmount("/mnt").unwrap();
    }
    std::fs::write(&img_path, disk.bytes_snapshot()).unwrap();
    let fsck = Command::new("e2fsck")
        .args(["-f", "-n"])
        .arg(&img_path)
        .output()
        .unwrap();
    assert!(
        fsck.status.success(),
        "e2fsck failed:\n{}",
        String::from_utf8_lossy(&fsck.stdout)
    );
}

#[cfg(not(miri))]
struct DeferRemove(std::path::PathBuf);
#[cfg(not(miri))]
impl Drop for DeferRemove {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
