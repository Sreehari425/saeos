//! Pure little-endian EXT2 on-disk structure encoding/decoding (Miri-safe).

use crate::fs::errno::{Errno, FsResult};
use crate::fs::inode::InodeKind;

pub const EXT2_MAGIC: u16 = 0xEF53;
pub const EXT2_BLOCK_SIZE: usize = 4096;
pub const EXT2_ROOT_INO: u32 = 2;

pub const EXT2_VALID_FS: u16 = 1;
pub const EXT2_ERROR_FS: u16 = 2;

pub const INCOMPAT_FILETYPE: u32 = 0x0002;
pub const RO_COMPAT_SPARSE_SUPER: u32 = 0x0001;
pub const RO_COMPAT_LARGE_FILE: u32 = 0x0002;
pub const RO_COMPAT_BTREE_DIR: u32 = 0x0004;

pub const SUPPORTED_INCOMPAT: u32 = INCOMPAT_FILETYPE;
pub const SUPPORTED_RO_COMPAT: u32 =
    RO_COMPAT_SPARSE_SUPER | RO_COMPAT_LARGE_FILE | RO_COMPAT_BTREE_DIR;

pub const S_IFMT: u16 = 0xF000;
pub const S_IFIFO: u16 = 0x1000;
pub const S_IFCHR: u16 = 0x2000;
pub const S_IFDIR: u16 = 0x4000;
pub const S_IFBLK: u16 = 0x6000;
pub const S_IFREG: u16 = 0x8000;
pub const S_IFLNK: u16 = 0xA000;
pub const S_IFSOCK: u16 = 0xC000;

pub const FT_UNKNOWN: u8 = 0;
pub const FT_REG_FILE: u8 = 1;
pub const FT_DIR: u8 = 2;
pub const FT_CHRDEV: u8 = 3;
pub const FT_BLKDEV: u8 = 4;
pub const FT_FIFO: u8 = 5;
pub const FT_SOCK: u8 = 6;
pub const FT_SYMLINK: u8 = 7;

pub const PTRS_PER_BLOCK: u64 = (EXT2_BLOCK_SIZE / 4) as u64; // 1024
pub const DIRECT_BLOCKS: u64 = 12;
pub const SINGLE_LIMIT: u64 = DIRECT_BLOCKS + PTRS_PER_BLOCK;
pub const DOUBLE_LIMIT: u64 = SINGLE_LIMIT + PTRS_PER_BLOCK * PTRS_PER_BLOCK;
pub const TRIPLE_LIMIT: u64 = DOUBLE_LIMIT + PTRS_PER_BLOCK * PTRS_PER_BLOCK * PTRS_PER_BLOCK;

#[inline]
pub fn read_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
pub fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
pub fn write_u16(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

#[inline]
pub fn write_u32(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

pub fn mode_to_kind(mode: u16) -> InodeKind {
    match mode & S_IFMT {
        S_IFREG => InodeKind::File,
        S_IFDIR => InodeKind::Directory,
        S_IFCHR => InodeKind::CharDevice,
        S_IFBLK => InodeKind::BlockDevice,
        S_IFLNK => InodeKind::Symlink,
        S_IFSOCK => InodeKind::Socket,
        S_IFIFO => InodeKind::Pipe,
        _ => InodeKind::File,
    }
}

pub fn kind_to_mode(kind: InodeKind) -> u16 {
    match kind {
        InodeKind::File => S_IFREG,
        InodeKind::Directory => S_IFDIR,
        InodeKind::CharDevice => S_IFCHR,
        InodeKind::BlockDevice => S_IFBLK,
        InodeKind::Symlink => S_IFLNK,
        InodeKind::Socket => S_IFSOCK,
        InodeKind::Pipe => S_IFIFO,
    }
}

pub fn kind_to_ft(kind: InodeKind) -> u8 {
    match kind {
        InodeKind::File => FT_REG_FILE,
        InodeKind::Directory => FT_DIR,
        InodeKind::CharDevice => FT_CHRDEV,
        InodeKind::BlockDevice => FT_BLKDEV,
        InodeKind::Symlink => FT_SYMLINK,
        InodeKind::Socket => FT_SOCK,
        InodeKind::Pipe => FT_FIFO,
    }
}

pub fn ft_to_kind(ft: u8) -> Option<InodeKind> {
    match ft {
        FT_REG_FILE => Some(InodeKind::File),
        FT_DIR => Some(InodeKind::Directory),
        FT_CHRDEV => Some(InodeKind::CharDevice),
        FT_BLKDEV => Some(InodeKind::BlockDevice),
        FT_SYMLINK => Some(InodeKind::Symlink),
        FT_SOCK => Some(InodeKind::Socket),
        FT_FIFO => Some(InodeKind::Pipe),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct Superblock {
    pub inodes_count: u32,
    pub blocks_count: u32,
    pub reserved_blocks_count: u32,
    pub free_blocks_count: u32,
    pub free_inodes_count: u32,
    pub first_data_block: u32,
    pub block_size: usize,
    pub blocks_per_group: u32,
    pub inodes_per_group: u32,
    pub state: u16,
    pub rev_level: u32,
    pub first_ino: u32,
    pub inode_size: u16,
    pub feature_compat: u32,
    pub feature_incompat: u32,
    pub feature_ro_compat: u32,
    pub group_count: u32,
}

impl Superblock {
    pub fn parse(sb_bytes: &[u8]) -> FsResult<Self> {
        if sb_bytes.len() < 1024 {
            return Err(Errno::EINVAL);
        }
        let magic = read_u16(sb_bytes, 56);
        if magic != EXT2_MAGIC {
            return Err(Errno::EINVAL);
        }
        let log_block_size = read_u32(sb_bytes, 24);
        if log_block_size > 2 {
            return Err(Errno::EINVAL);
        }
        let block_size = 1024usize << log_block_size;
        if block_size != EXT2_BLOCK_SIZE {
            // Current implementation requires 4 KiB ext2 block size (1:1 with page cache).
            return Err(Errno::EOPNOTSUPP);
        }
        let inodes_count = read_u32(sb_bytes, 0);
        let blocks_count = read_u32(sb_bytes, 4);
        let reserved_blocks_count = read_u32(sb_bytes, 8);
        let free_blocks_count = read_u32(sb_bytes, 12);
        let free_inodes_count = read_u32(sb_bytes, 16);
        let first_data_block = read_u32(sb_bytes, 20);
        let blocks_per_group = read_u32(sb_bytes, 32);
        let inodes_per_group = read_u32(sb_bytes, 40);
        let state = read_u16(sb_bytes, 58);
        let rev_level = read_u32(sb_bytes, 76);
        let (first_ino, inode_size, feature_compat, feature_incompat, feature_ro_compat) =
            if rev_level >= 1 {
                (
                    read_u32(sb_bytes, 84),
                    read_u16(sb_bytes, 88),
                    read_u32(sb_bytes, 92),
                    read_u32(sb_bytes, 96),
                    read_u32(sb_bytes, 100),
                )
            } else {
                (11, 128, 0, 0, 0)
            };

        if blocks_count == 0
            || inodes_count == 0
            || blocks_per_group == 0
            || inodes_per_group == 0
            || inode_size < 128
            || !inode_size.is_power_of_two()
            || usize::from(inode_size) > block_size
        {
            return Err(Errno::EINVAL);
        }
        if feature_incompat & !SUPPORTED_INCOMPAT != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        let group_count = blocks_count
            .saturating_sub(first_data_block)
            .div_ceil(blocks_per_group);
        if group_count == 0 {
            return Err(Errno::EINVAL);
        }

        Ok(Self {
            inodes_count,
            blocks_count,
            reserved_blocks_count,
            free_blocks_count,
            free_inodes_count,
            first_data_block,
            block_size,
            blocks_per_group,
            inodes_per_group,
            state,
            rev_level,
            first_ino,
            inode_size,
            feature_compat,
            feature_incompat,
            feature_ro_compat,
            group_count,
        })
    }

    pub fn has_filetype(&self) -> bool {
        self.feature_incompat & INCOMPAT_FILETYPE != 0
    }

    pub fn requires_read_only(&self) -> bool {
        self.feature_ro_compat & !SUPPORTED_RO_COMPAT != 0
    }
}

#[derive(Debug, Clone, Copy)]
pub struct GroupDesc {
    pub block_bitmap: u32,
    pub inode_bitmap: u32,
    pub inode_table: u32,
    pub free_blocks_count: u16,
    pub free_inodes_count: u16,
    pub used_dirs_count: u16,
}

impl GroupDesc {
    pub const SIZE: usize = 32;

    pub fn parse(bytes: &[u8]) -> Self {
        Self {
            block_bitmap: read_u32(bytes, 0),
            inode_bitmap: read_u32(bytes, 4),
            inode_table: read_u32(bytes, 8),
            free_blocks_count: read_u16(bytes, 12),
            free_inodes_count: read_u16(bytes, 14),
            used_dirs_count: read_u16(bytes, 16),
        }
    }

    pub fn encode(&self, out: &mut [u8]) {
        write_u32(out, 0, self.block_bitmap);
        write_u32(out, 4, self.inode_bitmap);
        write_u32(out, 8, self.inode_table);
        write_u16(out, 12, self.free_blocks_count);
        write_u16(out, 14, self.free_inodes_count);
        write_u16(out, 16, self.used_dirs_count);
    }
}

#[derive(Debug, Clone)]
pub struct RawInode {
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub atime: u32,
    pub ctime: u32,
    pub mtime: u32,
    pub dtime: u32,
    pub links_count: u16,
    pub blocks_512: u32,
    pub flags: u32,
    pub block: [u32; 15],
    pub generation: u32,
}

impl RawInode {
    pub fn parse(bytes: &[u8]) -> Self {
        let mode = read_u16(bytes, 0);
        let uid_lo = u32::from(read_u16(bytes, 2));
        let size_lo = u64::from(read_u32(bytes, 4));
        let atime = read_u32(bytes, 8);
        let ctime = read_u32(bytes, 12);
        let mtime = read_u32(bytes, 16);
        let dtime = read_u32(bytes, 20);
        let gid_lo = u32::from(read_u16(bytes, 24));
        let links_count = read_u16(bytes, 26);
        let blocks_512 = read_u32(bytes, 28);
        let flags = read_u32(bytes, 32);
        let mut block = [0u32; 15];
        for (i, slot) in block.iter_mut().enumerate() {
            *slot = read_u32(bytes, 40 + i * 4);
        }
        let generation = read_u32(bytes, 100);
        let size_hi = if (mode & S_IFMT) == S_IFREG {
            u64::from(read_u32(bytes, 108))
        } else {
            0
        };
        let uid_hi = u32::from(read_u16(bytes, 120));
        let gid_hi = u32::from(read_u16(bytes, 122));
        Self {
            mode,
            uid: uid_lo | (uid_hi << 16),
            gid: gid_lo | (gid_hi << 16),
            size: size_lo | (size_hi << 32),
            atime,
            ctime,
            mtime,
            dtime,
            links_count,
            blocks_512,
            flags,
            block,
            generation,
        }
    }

    pub fn encode(&self, out: &mut [u8]) {
        // Zero any extra bytes beyond the 128-byte core when initializing fresh inodes,
        // while preserving fields we explicitly write below.
        write_u16(out, 0, self.mode);
        write_u16(out, 2, (self.uid & 0xffff) as u16);
        write_u32(out, 4, (self.size & 0xffff_ffff) as u32);
        write_u32(out, 8, self.atime);
        write_u32(out, 12, self.ctime);
        write_u32(out, 16, self.mtime);
        write_u32(out, 20, self.dtime);
        write_u16(out, 24, (self.gid & 0xffff) as u16);
        write_u16(out, 26, self.links_count);
        write_u32(out, 28, self.blocks_512);
        write_u32(out, 32, self.flags);
        for (i, &b) in self.block.iter().enumerate() {
            write_u32(out, 40 + i * 4, b);
        }
        write_u32(out, 100, self.generation);
        if (self.mode & S_IFMT) == S_IFREG {
            write_u32(out, 108, (self.size >> 32) as u32);
        }
        write_u16(out, 120, ((self.uid >> 16) & 0xffff) as u16);
        write_u16(out, 122, ((self.gid >> 16) & 0xffff) as u16);
    }

    pub fn kind(&self) -> InodeKind {
        mode_to_kind(self.mode)
    }

    pub fn inline_symlink_bytes(&self) -> [u8; 60] {
        let mut out = [0u8; 60];
        for (i, &w) in self.block.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        out
    }

    pub fn set_inline_symlink_bytes(&mut self, data: &[u8]) {
        let mut raw = [0u8; 60];
        raw[..data.len()].copy_from_slice(data);
        for (i, w) in self.block.iter_mut().enumerate() {
            *w = u32::from_le_bytes([raw[i * 4], raw[i * 4 + 1], raw[i * 4 + 2], raw[i * 4 + 3]]);
        }
    }
}

/// Minimum 4-byte aligned record length for a directory entry with `name_len` bytes.
#[inline]
pub const fn dir_rec_len(name_len: usize) -> usize {
    (8 + name_len + 3) & !3
}
