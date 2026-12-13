//! Checked little-endian ELF64 access shared by exec and the interpreter.
#![no_std]
pub const PHENT: usize = 56;
pub const LOAD: u32 = 1;
pub const DYNAMIC: u32 = 2;
pub const INTERP: u32 = 3;
pub const TLS: u32 = 7;
pub const RELRO: u32 = 0x6474e552;

pub fn field<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..)?.get(..N)?.try_into().ok()
}

pub fn headers(bytes: &[u8]) -> Option<&[[u8; PHENT]]> {
    if bytes.get(..7)? != b"\x7fELF\x02\x01\x01"
        || u16::from_le_bytes(field(bytes, 18)?) != 62
        || u32::from_le_bytes(field(bytes, 20)?) != 1
        || usize::from(u16::from_le_bytes(field(bytes, 54)?)) != PHENT
    {
        return None;
    }
    let start = u64::from_le_bytes(field(bytes, 32)?) as usize;
    let count = u16::from_le_bytes(field(bytes, 56)?) as usize;
    if !(1..=64).contains(&count) {
        return None;
    }
    Some(bytes.get(start..)?.get(..count * PHENT)?.as_chunks().0)
}

pub const RUNTIME_V2: usize = 2;
pub const RUNTIME_V3: usize = 3;
pub const RUNTIME_VERSION: usize = 5;

/// Private interface passed by the interpreter to Scrt1 in rdx.
#[repr(C)]
pub struct Runtime {
    pub version: usize,
    pub init: extern "C" fn(),
    pub fini: extern "C" fn(),
    pub alloc_tls: extern "C" fn(*mut u64) -> usize,
    pub release_tls: extern "C" fn(usize),
    pub tls: extern "C" fn(usize, usize) -> usize,
    pub open: extern "C" fn(*const u8, i32, usize, *mut u8) -> usize,
    pub symbol: extern "C" fn(usize, *const u8, usize, *mut u8) -> usize,
    pub close: extern "C" fn(usize, *mut u8) -> i32,
    pub live_allocations: extern "C" fn() -> usize,
    pub pin: extern "C" fn(usize, bool),
}

pub fn sysv_hash(name: &[u8]) -> u32 {
    let mut h = 0u32;
    for &byte in name {
        h = (h << 4).wrapping_add(byte as u32);
        let high = h & 0xf0000000;
        h = (h ^ (high >> 24)) & !high;
    }
    h
}

pub fn gnu_hash(name: &[u8]) -> u32 {
    name.iter()
        .fold(5381u32, |h, &b| h.wrapping_mul(33).wrapping_add(b as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_hash_vectors() {
        assert_eq!(sysv_hash(b"printf"), 0x77905a6);
        assert_eq!(gnu_hash(b"printf"), 0x156b2bb8);
        assert_eq!(sysv_hash(b""), 0);
        assert_eq!(gnu_hash(b""), 5381);
    }

    #[test]
    fn malformed_program_header_ranges() {
        let mut bytes = [0; 128];
        bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        bytes[18] = 62;
        bytes[20] = 1;
        bytes[54] = 56;
        bytes[56] = 1;
        bytes[32] = 64;
        assert_eq!(headers(&bytes).unwrap().len(), 1);
        assert!(headers(&bytes[..119]).is_none());
        bytes[32..40].fill(255);
        assert!(headers(&bytes).is_none());
    }
}

/// The v2 prefix must stay byte-for-byte compatible with DynaSae 1.2.
#[repr(C)]
pub struct RuntimeV3 {
    pub base: Runtime,
    pub versioned_symbol: extern "C" fn(usize, *const u8, *const u8, usize, *mut u8) -> usize,
}

pub mod version;

pub mod link;
