//! ELF64 executables: validation and a load plan.
//!
//! Plan all mappings before replacing the process. Only the interpreter
//! may be a self-relocating ET_DYN without PT_INTERP.

use crate::fs::Errno;
use alloc::vec::Vec;
use saeos_elf::{DYNAMIC as PT_DYNAMIC, INTERP as PT_INTERP, LOAD as PT_LOAD};

pub const PAGE_SIZE: u64 = 4096;

const PT_PHDR: u32 = 6;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;
const ET_EXEC: u16 = 2;
pub const INTERP_BASE: u64 = 0x4000_0000_0000;
const PIE_BASE: u64 = 0x4000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentFlags {
    pub read: bool,
    pub write: bool,
    pub execute: bool,
}

/// One `PT_LOAD` segment, rounded out to whole pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// First page of the segment.
    pub start: u64,
    /// One past the last page (page-aligned).
    pub end: u64,
    pub flags: SegmentFlags,
    /// The segment's file bytes go at `vaddr`, `file_offset..+file_size`;
    /// the rest up to `vaddr + mem_size` (`.bss`) is zero.
    pub vaddr: u64,
    pub file_offset: u64,
    pub file_size: u64,
    pub mem_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadPlan {
    pub entry: u64,
    /// Where the program headers are in the loaded image (`AT_PHDR`).
    pub phdr_vaddr: u64,
    pub phnum: u64,
    pub segments: Vec<Segment>,
}

fn u16_at(file: &[u8], offset: usize) -> Result<u16, Errno> {
    file.get(offset..offset + 2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
        .ok_or(Errno::ENOEXEC)
}

fn u32_at(file: &[u8], offset: usize) -> Result<u32, Errno> {
    file.get(offset..offset + 4)
        .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
        .ok_or(Errno::ENOEXEC)
}

fn u64_at(file: &[u8], offset: usize) -> Result<u64, Errno> {
    file.get(offset..offset + 8)
        .map(|bytes| u64::from_le_bytes(bytes.try_into().unwrap()))
        .ok_or(Errno::ENOEXEC)
}

/// Validate `file` and describe how to load it below `user_top`.
pub fn plan(file: &[u8], user_top: u64) -> Result<LoadPlan, Errno> {
    Ok(program(file, user_top, false)?.0)
}

pub fn program(
    file: &[u8],
    user_top: u64,
    interpreter: bool,
) -> Result<(LoadPlan, Option<&str>), Errno> {
    let headers = saeos_elf::headers(file).ok_or(Errno::ENOEXEC)?;
    let bias = match (u16_at(file, 16)?, interpreter) {
        (ET_EXEC, false) => 0,
        (3, false) => PIE_BASE,
        (3, true) => INTERP_BASE,
        _ => return Err(Errno::ENOEXEC),
    };
    let relocate = |address: u64| address.checked_add(bias).ok_or(Errno::ENOEXEC);
    let entry = relocate(u64_at(file, 24)?)?;
    let phoff = u64_at(file, 32)?;
    let phnum = headers.len();
    let mut path = None;
    let mut dynamic = None;
    let mut segments: Vec<Segment> = Vec::new();
    let mut phdr_vaddr = None;
    for header in headers {
        let kind = u32_at(header, 0)?;
        let flags = u32_at(header, 4)?;
        let offset = u64_at(header, 8)?;
        let vaddr = u64_at(header, 16)?;
        let file_size = u64_at(header, 32)?;
        let mem_size = u64_at(header, 40)?;
        match kind {
            PT_INTERP => {
                if interpreter || path.is_some() || !(2..=4096).contains(&file_size) {
                    return Err(Errno::ENOEXEC);
                }
                let bytes = file
                    .get(offset as usize..)
                    .and_then(|s| s.get(..file_size as usize))
                    .ok_or(Errno::ENOEXEC)?;
                let name = core::ffi::CStr::from_bytes_with_nul(bytes)
                    .ok()
                    .and_then(|s| s.to_str().ok())
                    .ok_or(Errno::ENOEXEC)?;
                if !name.starts_with('/') {
                    return Err(Errno::ENOEXEC);
                }
                path = Some(name);
            }
            PT_DYNAMIC => {
                if dynamic.is_some()
                    || file_size < 16
                    || file_size % 16 != 0
                    || file_size > mem_size
                {
                    return Err(Errno::ENOEXEC);
                }
                dynamic = Some((relocate(vaddr)?, offset, file_size));
            }
            PT_PHDR => phdr_vaddr = Some(relocate(vaddr)?),
            PT_LOAD => {}
            _ => continue,
        }
        if kind != PT_LOAD || mem_size == 0 {
            continue;
        }
        let align = u64_at(header, 48)?;
        if align > 1
            && (!align.is_power_of_two() || vaddr % align != offset % align || bias % align != 0)
        {
            return Err(Errno::ENOEXEC);
        }
        let vaddr = relocate(vaddr)?;
        let flags = SegmentFlags {
            read: flags & PF_R != 0,
            write: flags & PF_W != 0,
            execute: flags & PF_X != 0,
        };
        let file_end = offset.checked_add(file_size).ok_or(Errno::ENOEXEC)?;
        let mem_end = vaddr.checked_add(mem_size).ok_or(Errno::ENOEXEC)?;
        if file_size > mem_size
            || file_end > file.len() as u64
            || vaddr % PAGE_SIZE != offset % PAGE_SIZE
            || (flags.write && flags.execute)
            || vaddr < PAGE_SIZE
        {
            return Err(Errno::ENOEXEC);
        }
        let start = vaddr & !(PAGE_SIZE - 1);
        let end = mem_end
            .checked_next_multiple_of(PAGE_SIZE)
            .ok_or(Errno::ENOEXEC)?;
        if end > user_top
            || segments
                .iter()
                .any(|other| start < other.end && other.start < end)
        {
            return Err(Errno::ENOEXEC);
        }
        segments.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        segments.push(Segment {
            start,
            end,
            flags,
            vaddr,
            file_offset: offset,
            file_size,
            mem_size,
        });
    }
    if segments.is_empty() {
        return Err(Errno::ENOEXEC);
    }
    let executable = |address: u64| {
        segments.iter().any(|segment| {
            segment.flags.execute
                && segment.vaddr <= address
                && address < segment.vaddr + segment.mem_size
        })
    };
    if !executable(entry) {
        return Err(Errno::ENOEXEC);
    }
    // Without PT_PHDR, the headers are visible if a segment maps their
    // file bytes (static executables normally load them in the first one).
    let phdr_vaddr = phdr_vaddr
        .or_else(|| {
            segments
                .iter()
                .find(|segment| {
                    segment.file_offset <= phoff
                        && phoff + (phnum * saeos_elf::PHENT) as u64
                            <= segment.file_offset + segment.file_size
                })
                .map(|segment| segment.vaddr + (phoff - segment.file_offset))
        })
        .unwrap_or(0);
    if (bias != 0 || path.is_some()) && dynamic.is_none() {
        return Err(Errno::ENOEXEC);
    }
    if let Some((address, offset, size)) = dynamic {
        let covers = |addr: u64, off: u64, len: u64| {
            segments.iter().any(|seg| {
                seg.flags.read
                    && off >= seg.file_offset
                    && off
                        .checked_add(len)
                        .is_some_and(|end| end <= seg.file_offset + seg.file_size)
                    && seg.vaddr + (off - seg.file_offset) == addr
            })
        };
        if !phdr_vaddr.is_multiple_of(8)
            || !covers(address, offset, size)
            || !covers(phdr_vaddr, phoff, (phnum * saeos_elf::PHENT) as u64)
        {
            return Err(Errno::ENOEXEC);
        }
        if !interpreter && path.is_none() {
            // A standalone static PIE (including ldd) must self-relocate.
            let tags = file[offset as usize..(offset + size) as usize]
                .as_chunks::<16>()
                .0;
            let mut pie = false;
            for tag in tags {
                match u64_at(tag, 0)? {
                    0 => break,
                    1 => return Err(Errno::ENOEXEC),
                    0x6ffffffb => pie = u64_at(tag, 8)? & 0x08000000 != 0,
                    _ => {}
                }
            }
            if !pie || bias == 0 {
                return Err(Errno::ENOEXEC);
            }
        }
    }
    Ok((
        LoadPlan {
            entry,
            phdr_vaddr,
            phnum: phnum as u64,
            segments,
        },
        path,
    ))
}

/// Validate an ELF64 executable directly from an `Inode`, reading only the ELF
/// header, program headers, optional `PT_INTERP`, and optional `PT_DYNAMIC`
/// without copying the entire binary into RAM.
#[cfg(not(host_model))]
pub fn program_from_inode(
    inode: &dyn crate::fs::Inode,
    user_top: u64,
    interpreter: bool,
) -> Result<(LoadPlan, Option<alloc::string::String>), Errno> {
    use alloc::string::ToString;
    let file_len = inode.stat().size;
    if file_len < 64 {
        return Err(Errno::ENOEXEC);
    }
    let mut ehdr = [0u8; 64];
    let mut filled = 0;
    while filled < 64 {
        match inode.read_at(filled as u64, &mut ehdr[filled..])? {
            0 => return Err(Errno::ENOEXEC),
            n => filled += n,
        }
    }
    if &ehdr[0..4] != b"\x7fELF"
        || ehdr[4] != 2
        || ehdr[5] != 1
        || ehdr[6] != 1
        || u16_at(&ehdr, 18)? != 62
        || u32_at(&ehdr, 20)? != 1
    {
        return Err(Errno::ENOEXEC);
    }
    let bias = match (u16_at(&ehdr, 16)?, interpreter) {
        (ET_EXEC, false) => 0,
        (3, false) => PIE_BASE,
        (3, true) => INTERP_BASE,
        _ => return Err(Errno::ENOEXEC),
    };
    let relocate = |address: u64| address.checked_add(bias).ok_or(Errno::ENOEXEC);
    let entry = relocate(u64_at(&ehdr, 24)?)?;
    let phoff = u64_at(&ehdr, 32)?;
    let phentsize = usize::from(u16_at(&ehdr, 54)?);
    let phnum = usize::from(u16_at(&ehdr, 56)?);
    if phentsize != saeos_elf::PHENT || phnum == 0 || phnum > 1024 {
        return Err(Errno::ENOEXEC);
    }
    let ph_bytes = phnum.checked_mul(phentsize).ok_or(Errno::ENOEXEC)?;
    if phoff
        .checked_add(ph_bytes as u64)
        .is_none_or(|end| end > file_len)
    {
        return Err(Errno::ENOEXEC);
    }
    let mut ph_buf = alloc::vec![0u8; ph_bytes];
    let mut read_ph = 0;
    while read_ph < ph_bytes {
        match inode.read_at(phoff + read_ph as u64, &mut ph_buf[read_ph..])? {
            0 => return Err(Errno::ENOEXEC),
            n => read_ph += n,
        }
    }

    let mut path: Option<alloc::string::String> = None;
    let mut dynamic = None;
    let mut segments: Vec<Segment> = Vec::new();
    let mut phdr_vaddr = None;
    for header in ph_buf.chunks_exact(phentsize) {
        let kind = u32_at(header, 0)?;
        let flags = u32_at(header, 4)?;
        let offset = u64_at(header, 8)?;
        let vaddr = u64_at(header, 16)?;
        let file_size = u64_at(header, 32)?;
        let mem_size = u64_at(header, 40)?;
        match kind {
            PT_INTERP => {
                if interpreter || path.is_some() || !(2..=4096).contains(&file_size) {
                    return Err(Errno::ENOEXEC);
                }
                if offset
                    .checked_add(file_size)
                    .is_none_or(|end| end > file_len)
                {
                    return Err(Errno::ENOEXEC);
                }
                let mut ibuf = alloc::vec![0u8; file_size as usize];
                let mut got = 0;
                while got < ibuf.len() {
                    match inode.read_at(offset + got as u64, &mut ibuf[got..])? {
                        0 => return Err(Errno::ENOEXEC),
                        n => got += n,
                    }
                }
                let name = core::ffi::CStr::from_bytes_with_nul(&ibuf)
                    .ok()
                    .and_then(|s| s.to_str().ok())
                    .ok_or(Errno::ENOEXEC)?;
                if !name.starts_with('/') {
                    return Err(Errno::ENOEXEC);
                }
                path = Some(name.to_string());
            }
            PT_DYNAMIC => {
                if dynamic.is_some()
                    || file_size < 16
                    || file_size % 16 != 0
                    || file_size > mem_size
                {
                    return Err(Errno::ENOEXEC);
                }
                dynamic = Some((relocate(vaddr)?, offset, file_size));
            }
            PT_PHDR => phdr_vaddr = Some(relocate(vaddr)?),
            PT_LOAD => {}
            _ => continue,
        }
        if kind != PT_LOAD || mem_size == 0 {
            continue;
        }
        let align = u64_at(header, 48)?;
        if align > 1
            && (!align.is_power_of_two() || vaddr % align != offset % align || bias % align != 0)
        {
            return Err(Errno::ENOEXEC);
        }
        let vaddr = relocate(vaddr)?;
        let flags = SegmentFlags {
            read: flags & PF_R != 0,
            write: flags & PF_W != 0,
            execute: flags & PF_X != 0,
        };
        let file_end = offset.checked_add(file_size).ok_or(Errno::ENOEXEC)?;
        let mem_end = vaddr.checked_add(mem_size).ok_or(Errno::ENOEXEC)?;
        if file_size > mem_size
            || file_end > file_len
            || vaddr % PAGE_SIZE != offset % PAGE_SIZE
            || (flags.write && flags.execute)
            || vaddr < PAGE_SIZE
        {
            return Err(Errno::ENOEXEC);
        }
        let start = vaddr & !(PAGE_SIZE - 1);
        let end = mem_end
            .checked_next_multiple_of(PAGE_SIZE)
            .ok_or(Errno::ENOEXEC)?;
        if end > user_top
            || segments
                .iter()
                .any(|other| start < other.end && other.start < end)
        {
            return Err(Errno::ENOEXEC);
        }
        segments.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        segments.push(Segment {
            start,
            end,
            flags,
            vaddr,
            file_offset: offset,
            file_size,
            mem_size,
        });
    }
    if segments.is_empty() {
        return Err(Errno::ENOEXEC);
    }
    let executable = |address: u64| {
        segments.iter().any(|segment| {
            segment.flags.execute
                && segment.vaddr <= address
                && address < segment.vaddr + segment.mem_size
        })
    };
    if !executable(entry) {
        return Err(Errno::ENOEXEC);
    }
    let phdr_vaddr = phdr_vaddr
        .or_else(|| {
            segments
                .iter()
                .find(|segment| {
                    segment.file_offset <= phoff
                        && phoff + (phnum * saeos_elf::PHENT) as u64
                            <= segment.file_offset + segment.file_size
                })
                .map(|segment| segment.vaddr + (phoff - segment.file_offset))
        })
        .unwrap_or(0);
    if (bias != 0 || path.is_some()) && dynamic.is_none() {
        return Err(Errno::ENOEXEC);
    }
    if let Some((address, offset, size)) = dynamic {
        let covers = |addr: u64, off: u64, len: u64| {
            segments.iter().any(|seg| {
                seg.flags.read
                    && off >= seg.file_offset
                    && off
                        .checked_add(len)
                        .is_some_and(|end| end <= seg.file_offset + seg.file_size)
                    && seg.vaddr + (off - seg.file_offset) == addr
            })
        };
        if !phdr_vaddr.is_multiple_of(8)
            || !covers(address, offset, size)
            || !covers(phdr_vaddr, phoff, (phnum * saeos_elf::PHENT) as u64)
        {
            return Err(Errno::ENOEXEC);
        }
        if !interpreter && path.is_none() {
            if size > 64 * 1024 {
                return Err(Errno::ENOEXEC);
            }
            let mut dbuf = alloc::vec![0u8; size as usize];
            let mut got = 0;
            while got < dbuf.len() {
                match inode.read_at(offset + got as u64, &mut dbuf[got..])? {
                    0 => return Err(Errno::ENOEXEC),
                    n => got += n,
                }
            }
            let mut pie = false;
            for tag in dbuf.chunks_exact(16) {
                match u64_at(tag, 0)? {
                    0 => break,
                    1 => return Err(Errno::ENOEXEC),
                    0x6ffffffb => pie = u64_at(tag, 8)? & 0x08000000 != 0,
                    _ => {}
                }
            }
            if !pie || bias == 0 {
                return Err(Errno::ENOEXEC);
            }
        }
    }
    Ok((
        LoadPlan {
            entry,
            phdr_vaddr,
            phnum: phnum as u64,
            segments,
        },
        path,
    ))
}

impl LoadPlan {
    /// The bytes of page `page` (a page-aligned address inside `segment`)
    /// as loaded: file bytes where the segment has them, zero elsewhere.
    pub fn page_contents(segment: &Segment, file: &[u8], page: u64, out: &mut [u8; 4096]) {
        out.fill(0);
        segment.copy_file_bytes(file, page, out);
    }
}

impl Segment {
    /// Copy the file-backed part of `page` into an already zeroed frame.
    /// Returns the number of bytes copied.
    pub fn copy_file_bytes(&self, file: &[u8], page: u64, out: &mut [u8; 4096]) -> usize {
        let data_start = self.vaddr;
        let data_end = self.vaddr + self.file_size;
        let from = page.max(data_start);
        let to = (page + PAGE_SIZE).min(data_end);
        if from >= to {
            return 0;
        }
        let source = (self.file_offset + (from - self.vaddr)) as usize;
        let destination = (from - page) as usize;
        let length = (to - from) as usize;
        out[destination..destination + length].copy_from_slice(&file[source..source + length]);
        length
    }
}
