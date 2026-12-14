//! Userspace discovery and invocation of the kernel-injected ELF64 vDSO.
//!
//! At process startup (`start::init`), [`init`] reads `AT_SYSINFO_EHDR` from
//! the auxiliary vector, validates the in-memory ELF64 image mapped by the
//! kernel, and resolves `__vdso_clock_gettime`, `__vdso_gettimeofday`,
//! `__vdso_time`, and `__vdso_getcpu`. This single path works identically for
//! static Rust binaries, static C binaries, and dynamically linked `libc.so.1`.

use core::ffi::c_void;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::startinfo::{AT_SYSINFO_EHDR, StartInfo};

const MAX_VDSO_SIZE: usize = 16 * 1024;
const PT_LOAD: u32 = saeos_elf::LOAD;
const PT_DYNAMIC: u32 = saeos_elf::DYNAMIC;

const DT_NULL: u64 = 0;
const DT_HASH: u64 = 4;
const DT_STRTAB: u64 = 5;
const DT_SYMTAB: u64 = 6;
const DT_STRSZ: u64 = 10;
const DT_SYMENT: u64 = 11;
const DT_GNU_HASH: u64 = 0x6fff_fef5;

type VdsoClockGettime = unsafe extern "C" fn(i32, *mut c_void) -> i64;
type VdsoGettimeofday = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i64;
type VdsoTime = unsafe extern "C" fn(*mut i64) -> i64;
type VdsoGetcpu = unsafe extern "C" fn(*mut u32, *mut u32, *mut c_void) -> i64;

static VDSO_BASE: AtomicUsize = AtomicUsize::new(0);
static FN_CLOCK_GETTIME: AtomicUsize = AtomicUsize::new(0);
static FN_GETTIMEOFDAY: AtomicUsize = AtomicUsize::new(0);
static FN_TIME: AtomicUsize = AtomicUsize::new(0);
static FN_GETCPU: AtomicUsize = AtomicUsize::new(0);

fn u16_at(bytes: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(saeos_elf::field(bytes, off)?))
}

fn u32_at(bytes: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(saeos_elf::field(bytes, off)?))
}

fn u64_at(bytes: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(saeos_elf::field(bytes, off)?))
}

/// Resolve a defined global/weak symbol's virtual offset inside an in-memory
/// ELF64 shared object slice starting at virtual address 0.
///
/// Pure and bounds-checked so it can also be unit-tested in the host model.
pub fn resolve_in_slice(image: &[u8], name: &str) -> Option<usize> {
    let headers = saeos_elf::headers(image)?;
    // Must be ET_DYN.
    if u16_at(image, 16)? != 3 {
        return None;
    }

    let mut load_end = 0usize;
    let mut dynamic: Option<(usize, usize)> = None;
    for header in headers {
        let kind = u32_at(header, 0)?;
        let vaddr = usize::try_from(u64_at(header, 16)?).ok()?;
        let memsz = usize::try_from(u64_at(header, 40)?).ok()?;
        if kind == PT_LOAD && memsz > 0 {
            let end = vaddr.checked_add(memsz)?;
            if end > image.len() {
                return None;
            }
            load_end = load_end.max(end);
        } else if kind == PT_DYNAMIC && memsz >= 16 {
            dynamic = Some((vaddr, memsz));
        }
    }
    if load_end == 0 {
        return None;
    }
    let (dyn_off, dyn_sz) = dynamic?;
    if dyn_off.checked_add(dyn_sz)? > load_end {
        return None;
    }

    let mut symtab = 0usize;
    let mut strtab = 0usize;
    let mut strsz = 0usize;
    let mut syment = 0usize;
    let mut hash = 0usize;
    let mut gnu_hash = 0usize;

    let mut cursor = dyn_off;
    while cursor + 16 <= dyn_off + dyn_sz {
        let tag = u64_at(image, cursor)?;
        let val = usize::try_from(u64_at(image, cursor + 8)?).ok()?;
        cursor += 16;
        match tag {
            DT_NULL => break,
            DT_HASH => hash = val,
            DT_GNU_HASH => gnu_hash = val,
            DT_STRTAB => strtab = val,
            DT_SYMTAB => symtab = val,
            DT_STRSZ => strsz = val,
            DT_SYMENT => syment = val,
            _ => {}
        }
    }

    if symtab == 0 || strtab == 0 || strsz == 0 || syment != 24 {
        return None;
    }
    let strings = image.get(strtab..strtab.checked_add(strsz)?)?;
    if strtab.checked_add(strsz)? > load_end {
        return None;
    }

    let sym_count = if hash != 0 {
        // DT_HASH: [nbucket: u32, nchain: u32, ...]
        let nchain = u32_at(image, hash.checked_add(4)?)? as usize;
        if nchain == 0 || nchain > 4096 {
            return None;
        }
        nchain
    } else if gnu_hash != 0 {
        // Fallback when only DT_GNU_HASH is present: derive upper bound from buckets/chains.
        let nbuckets = u32_at(image, gnu_hash)? as usize;
        let symoffset = u32_at(image, gnu_hash.checked_add(4)?)? as usize;
        let bloom_size = u32_at(image, gnu_hash.checked_add(8)?)? as usize;
        if nbuckets == 0 || bloom_size == 0 {
            return None;
        }
        let buckets_off = gnu_hash.checked_add(16)?.checked_add(bloom_size.checked_mul(8)?)?;
        let chains_off = buckets_off.checked_add(nbuckets.checked_mul(4)?)?;
        let mut max_sym = 0usize;
        for b in 0..nbuckets {
            let v = u32_at(image, buckets_off + b * 4)? as usize;
            if v > max_sym {
                max_sym = v;
            }
        }
        if max_sym == 0 {
            symoffset
        } else {
            let mut idx = max_sym.checked_sub(symoffset)?;
            loop {
                let entry = u32_at(image, chains_off.checked_add(idx.checked_mul(4)?)?)?;
                idx += 1;
                if idx > 4096 {
                    return None;
                }
                if entry & 1 != 0 {
                    break;
                }
            }
            symoffset + idx
        }
    } else {
        return None;
    };

    if symtab.checked_add(sym_count.checked_mul(24)?)? > load_end {
        return None;
    }

    let target = name.as_bytes();
    for i in 1..sym_count {
        let off = symtab + i * 24;
        let st_name = u32_at(image, off)? as usize;
        let st_info = *image.get(off + 4)?;
        let st_shndx = u16_at(image, off + 6)?;
        let st_value = usize::try_from(u64_at(image, off + 8)?).ok()?;
        let bind = st_info >> 4;
        if st_shndx == 0 || (bind != 1 && bind != 2) {
            continue;
        }
        let tail = strings.get(st_name..)?;
        let end = tail.iter().position(|&b| b == 0)?;
        if &tail[..end] == target && st_value < load_end {
            return Some(st_value);
        }
    }
    None
}

/// Discover the kernel-injected vDSO from `AT_SYSINFO_EHDR` and cache its
/// entry points. Safe to call once at startup; silently no-ops if absent.
pub fn init(info: &StartInfo) {
    let Some(ehdr) = info.aux(AT_SYSINFO_EHDR) else {
        return;
    };
    let base = ehdr as usize;
    if base == 0 || !base.is_multiple_of(4096) {
        return;
    }

    // First read the initial page to determine the total PT_LOAD extent safely.
    let first_page = unsafe { core::slice::from_raw_parts(base as *const u8, 4096) };
    let Some(headers) = saeos_elf::headers(first_page) else {
        return;
    };
    let mut extent = 0usize;
    for header in headers {
        let Some(kind) = u32_at(header, 0) else {
            return;
        };
        if kind == PT_LOAD {
            let (Some(vaddr), Some(memsz)) = (u64_at(header, 16), u64_at(header, 40)) else {
                return;
            };
            let Ok(vaddr) = usize::try_from(vaddr) else {
                return;
            };
            let Ok(memsz) = usize::try_from(memsz) else {
                return;
            };
            if let Some(end) = vaddr.checked_add(memsz) {
                extent = extent.max(end);
            }
        }
    }
    if extent == 0 || extent > MAX_VDSO_SIZE {
        return;
    }

    let image = unsafe { core::slice::from_raw_parts(base as *const u8, extent) };
    VDSO_BASE.store(base, Ordering::Release);
    if let Some(off) = resolve_in_slice(image, "__vdso_clock_gettime") {
        FN_CLOCK_GETTIME.store(base + off, Ordering::Release);
    }
    if let Some(off) = resolve_in_slice(image, "__vdso_gettimeofday") {
        FN_GETTIMEOFDAY.store(base + off, Ordering::Release);
    }
    if let Some(off) = resolve_in_slice(image, "__vdso_time") {
        FN_TIME.store(base + off, Ordering::Release);
    }
    if let Some(off) = resolve_in_slice(image, "__vdso_getcpu") {
        FN_GETCPU.store(base + off, Ordering::Release);
    }
}

/// Base virtual address of the mapped vDSO (`AT_SYSINFO_EHDR`), or `0` if absent.
#[inline]
pub fn base() -> usize {
    VDSO_BASE.load(Ordering::Acquire)
}

#[inline]
pub unsafe fn clock_gettime(clk_id: i32, tp: *mut c_void) -> Option<i64> {
    let addr = FN_CLOCK_GETTIME.load(Ordering::Acquire);
    if addr == 0 {
        return None;
    }
    let f: VdsoClockGettime = unsafe { core::mem::transmute(addr) };
    Some(unsafe { f(clk_id, tp) })
}

#[inline]
pub unsafe fn gettimeofday(tv: *mut c_void, tz: *mut c_void) -> Option<i64> {
    let addr = FN_GETTIMEOFDAY.load(Ordering::Acquire);
    if addr == 0 {
        return None;
    }
    let f: VdsoGettimeofday = unsafe { core::mem::transmute(addr) };
    Some(unsafe { f(tv, tz) })
}

#[inline]
pub unsafe fn time(tloc: *mut i64) -> Option<i64> {
    let addr = FN_TIME.load(Ordering::Acquire);
    if addr == 0 {
        return None;
    }
    let f: VdsoTime = unsafe { core::mem::transmute(addr) };
    Some(unsafe { f(tloc) })
}

#[inline]
pub unsafe fn getcpu(cpu: *mut u32, node: *mut u32) -> Option<i64> {
    let addr = FN_GETCPU.load(Ordering::Acquire);
    if addr == 0 {
        return None;
    }
    let f: VdsoGetcpu = unsafe { core::mem::transmute(addr) };
    Some(unsafe { f(cpu, node, core::ptr::null_mut()) })
}
