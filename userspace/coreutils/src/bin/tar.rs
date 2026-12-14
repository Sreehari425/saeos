//! Extract regular files and directories from gzip-compressed tar archives.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::{format, vec::Vec};
use libsaeos::prelude::*;
use libsaeos::{Args, entry, fs, io::File};

entry!(main);

const LIMIT: usize = 128 * 1024 * 1024;
const BLOCK: usize = 512;
type Result<T> = core::result::Result<T, &'static str>;

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < table.len() {
        let mut entry = byte as u32;
        let mut bits = 8;
        while bits != 0 {
            entry = (entry >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(entry & 1));
            bits -= 1;
        }
        table[byte] = entry;
        byte += 1;
    }
    table
};

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc = (crc >> 8) ^ CRC32_TABLE[((crc as u8) ^ byte) as usize];
    }
    !crc
}

fn gunzip(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 18 || !data.starts_with(&[0x1f, 0x8b, 8]) || data[3] & 0xe0 != 0 {
        return Err("invalid gzip header");
    }
    let (payload, trailer) = data.split_at(data.len() - 8);
    let flags = data[3];
    let mut position = 10;
    if flags & 4 != 0 {
        let length = payload
            .get(position..position + 2)
            .ok_or("truncated gzip extra field")?;
        position += 2 + usize::from(u16::from_le_bytes(length.try_into().unwrap()));
    }
    for flag in [8, 16] {
        if flags & flag != 0 {
            position += payload
                .get(position..)
                .and_then(|p| p.iter().position(|&b| b == 0))
                .ok_or("unterminated gzip header field")?
                + 1;
        }
    }
    if flags & 2 != 0 {
        let stored = payload
            .get(position..position + 2)
            .ok_or("truncated gzip header checksum")?;
        if u16::from_le_bytes(stored.try_into().unwrap()) != crc32(&payload[..position]) as u16 {
            return Err("invalid gzip header checksum");
        }
        position += 2;
    }
    let compressed = payload.get(position..).ok_or("truncated gzip header")?;
    let length = u32::from_le_bytes(trailer[4..].try_into().unwrap()) as usize;
    if length > LIMIT {
        return Err("gzip uncompressed size exceeds 64 MiB");
    }
    let mut bytes = alloc::vec![0; length];
    let mut inflater = miniz_oxide::inflate::core::DecompressorOxide::new();
    let (status, consumed, output) = miniz_oxide::inflate::core::decompress(
        &mut inflater,
        compressed,
        &mut bytes,
        0,
        miniz_oxide::inflate::core::inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
    );
    if status != miniz_oxide::inflate::TINFLStatus::Done
        || consumed != compressed.len()
        || output != length
        || crc32(&bytes) != u32::from_le_bytes(trailer[..4].try_into().unwrap())
    {
        return Err("invalid gzip data or checksum");
    }
    Ok(bytes)
}

fn octal(field: &[u8]) -> Result<usize> {
    let text = core::str::from_utf8(field).map_err(|_| "invalid tar number")?;
    usize::from_str_radix(text.trim_matches([' ', '\0']), 8).map_err(|_| "invalid tar number")
}

fn name(field: &[u8]) -> Result<&str> {
    let end = field.iter().position(|&c| c == 0).unwrap_or(field.len());
    core::str::from_utf8(&field[..end]).map_err(|_| "non-UTF-8 tar path")
}

fn safe(path: &str) -> bool {
    !path.is_empty() && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

struct Entry<'a> {
    path: String,
    data: &'a [u8],
    mode: u32,
    directory: bool,
}

fn entries(mut bytes: &[u8]) -> Result<Vec<Entry<'_>>> {
    let mut entries = Vec::new();
    loop {
        let (header, tail) = bytes
            .split_at_checked(BLOCK)
            .ok_or("truncated tar header")?;
        if header.iter().all(|&b| b == 0) {
            if tail.len() < BLOCK || tail.len() % BLOCK != 0 || tail.iter().any(|&b| b != 0) {
                return Err("invalid tar end marker");
            }
            return Ok(entries);
        }
        let checksum = header
            .iter()
            .enumerate()
            .map(|(i, &b)| usize::from(if (148..156).contains(&i) { b' ' } else { b }))
            .sum::<usize>();
        if octal(&header[148..156])? != checksum {
            return Err("invalid tar header checksum");
        }
        let directory = match header[156] {
            0 | b'0' => false,
            b'5' => true,
            _ => return Err("unsupported tar entry type"),
        };
        let member = name(&header[..100])?;
        let member = if directory {
            member.trim_end_matches('/')
        } else {
            member
        };
        let prefix = if &header[257..263] == b"ustar\0" {
            name(&header[345..500])?
        } else {
            ""
        };
        if !safe(member) || (!prefix.is_empty() && !safe(prefix)) {
            return Err("unsafe tar path");
        }
        let path = if prefix.is_empty() {
            String::from(member)
        } else {
            format!("{prefix}/{member}")
        };
        let size = octal(&header[124..136])?;
        if directory && size != 0 {
            return Err("tar directory contains data");
        }
        let padded = size
            .checked_next_multiple_of(BLOCK)
            .ok_or("tar entry too large")?;
        let (chunk, rest) = tail.split_at_checked(padded).ok_or("truncated tar entry")?;
        entries.push(Entry {
            path,
            data: &chunk[..size],
            directory,
            mode: octal(&header[100..108])? as u32 & 0o777,
        });
        bytes = rest;
    }
}

fn extract(archive: &str, destination: &str) -> Result<()> {
    let mut file = File::open(archive).map_err(|_| "cannot open archive")?;
    let mut input = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let count = file.read(&mut buffer).map_err(|_| "cannot read archive")?;
        if count == 0 {
            break;
        }
        if input.len() + count > LIMIT {
            return Err("gzip archive exceeds 64 MiB");
        }
        input.extend_from_slice(&buffer[..count]);
    }
    let bytes = gunzip(&input)?;
    let entries = entries(&bytes)?;
    for entry in entries.iter().filter(|entry| entry.directory) {
        let path = format!("{destination}/{}", entry.path);
        if let Err(error) = fs::create_dir(&path)
            && (error != libsaeos::errno::Errno::EEXIST
                || !fs::metadata(&path).is_ok_and(|m| m.file_type == fs::FileType::Directory))
        {
            eprintln!("tar: {path}: {error}");
            return Err("directory creation failed");
        }
    }
    for entry in entries.iter().filter(|entry| !entry.directory) {
        let path = format!("{destination}/{}", entry.path);
        if let Ok(metadata) = fs::metadata(&path)
            && metadata.file_type != fs::FileType::File
        {
            return Err("refusing to overwrite a non-regular file");
        }
        if let Err(error) = fs::write(&path, entry.data).and_then(|()| fs::chmod(&path, entry.mode))
        {
            eprintln!("tar: {path}: {error}");
            return Err("file extraction failed");
        }
    }
    Ok(())
}

fn main(_args: Args) -> i32 {
    let args = coreutils::arguments();
    let (archive, destination) = match args.as_slice() {
        ["-xzf", archive] => (*archive, "."),
        ["-xzf", archive, "-C", directory] => (*archive, *directory),
        _ => {
            eprintln!("usage: tar -xzf ARCHIVE [-C DIRECTORY]");
            return 2;
        }
    };
    match extract(archive, destination) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("tar: {archive}: {error}");
            1
        }
    }
}
