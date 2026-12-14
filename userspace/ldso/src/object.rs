//! A mapped ELF object owns its reservation until the final handle is closed.
//! Metadata is addressed through PT_LOAD bounds, independent of section headers.
use super::*;
use saeos_elf::{DYNAMIC, LOAD, RELRO, TLS};
const BAD: &str = "malformed ELF";
pub const PAGE: usize = 4096;
fn down(v: usize) -> usize {
    v & !(PAGE - 1)
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Header {
    pub kind: u32,
    flags: u32,
    offset: usize,
    pub addr: usize,
    physical: usize,
    pub filesz: usize,
    pub size: usize,
    pub align: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Symbol {
    pub name: u32,
    pub info: u8,
    pub other: u8,
    pub section: u16,
    pub value: usize,
    pub size: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Rela {
    pub offset: usize,
    pub info: usize,
    pub addend: usize,
}

// Only plain integer records can be borrowed directly from mapped ELF bytes.
pub trait ElfRecord: Copy {}
impl ElfRecord for usize {}
impl ElfRecord for u8 {}
impl ElfRecord for u32 {}
impl ElfRecord for [u32; 4] {}
impl ElfRecord for [u32; 2] {}
impl ElfRecord for [usize; 2] {}
impl ElfRecord for Rela {}
impl ElfRecord for Symbol {}

struct File(usize);
impl Drop for File {
    fn drop(&mut self) {
        call(3, self.0, 0, 0);
    }
}
pub struct Mapping(usize, usize);
impl Drop for Mapping {
    fn drop(&mut self) {
        call(11, self.0, self.1, 0);
    }
}

pub struct Program {
    pub object: Object,
    pub entry: usize,
    pub phdr: usize,
    pub phnum: usize,
}

#[derive(PartialEq)]
enum Mode {
    Library,
    Inspect,
    Program,
}

mod versions;
pub struct Query<'a> {
    pub name: &'a str,
    pub requested: Option<&'a str>,
    pub version_hash: Option<u32>,
    pub gnu: u32,
    pub sysv: u32,
}
impl<'a> Query<'a> {
    pub fn new(name: &'a str, requested: Option<&'a str>) -> Self {
        Self {
            name,
            requested,
            version_hash: requested.map(|v| saeos_elf::sysv_hash(v.as_bytes())),
            gnu: saeos_elf::gnu_hash(name.as_bytes()),
            sysv: saeos_elf::sysv_hash(name.as_bytes()),
        }
    }
}
pub struct Object {
    pub public: inspect::Public,
    pub meta: versions::Metadata,
    pub preload: bool,
    pub cached_scope: Vec<usize>,
    pub scope_epoch: usize,
    pub id: usize,
    pub path: String,
    pub identity: (usize, usize),
    pub base: usize,
    pub headers: Vec<Header>,
    _mapping: Option<Mapping>,
    tags: Vec<[usize; 2]>,
    pub deps: Vec<usize>,
    pub bindings: Vec<usize>,
    pub slots: Vec<plt::Slot>,
    pub refs: usize,
    pub pins: usize,
    pub tls_offset: usize,
    pub initialized: bool,
}

fn protect(base: usize, headers: &[Header]) -> Result<()> {
    for h in headers.iter().filter(|h| h.kind == RELRO && h.size != 0) {
        let start = down(h.addr);
        let end = h
            .addr
            .checked_add(h.size)
            .and_then(|v| v.checked_next_multiple_of(PAGE))
            .ok_or(BAD)?;
        if !headers.iter().any(|l| {
            l.kind == LOAD
                && down(l.addr) <= start
                && (l.addr + l.size).next_multiple_of(PAGE) >= end
        }) || call(10, base + start, end - start, 1) != 0
        {
            return Err("invalid GNU_RELRO".into());
        }
    }
    Ok(())
}
pub fn seal_self(base: usize) -> Result<()> {
    let bytes = unsafe { core::slice::from_raw_parts(base as *const u8, PAGE) };
    protect(base, &parse_headers(bytes)?)
}
fn parse_headers(bytes: &[u8]) -> Result<Vec<Header>> {
    let headers = saeos_elf::headers(bytes).ok_or(BAD)?;
    Ok(headers
        .iter()
        .map(|h| unsafe { ptr::read_unaligned(h.as_ptr().cast()) })
        .collect())
}
impl Object {
    pub fn interpreter(base: usize) -> Result<Self> {
        let headers =
            parse_headers(unsafe { core::slice::from_raw_parts(base as *const u8, PAGE) })?;
        Self::new(
            0,
            "/lib/ld-saeos-x86_64.so.1".into(),
            (0, 0),
            base,
            headers,
            None,
        )
    }
    pub fn vdso(base: usize) -> Result<Self> {
        let headers =
            parse_headers(unsafe { core::slice::from_raw_parts(base as *const u8, PAGE) })?;
        let mut obj = Self::new(0, "saeos-vdso.so.1".into(), (0, 0), base, headers, None)?;
        if obj.tag(14) != 0 {
            let soname = obj.text(obj.tag(14))?.to_string();
            let dyn_addr = obj
                .headers
                .iter()
                .find(|h| h.kind == DYNAMIC)
                .ok_or(BAD)?
                .addr;
            obj.public = inspect::Public::new(&soname, base, base.checked_add(dyn_addr).ok_or(BAD)?)?;
            obj.path = soname;
        }
        Ok(obj)
    }
    pub fn symbol_count(&self) -> usize {
        self.meta.count
    }
    pub fn symbol_ptr(&self, i: usize) -> usize {
        self.base + self.meta.symbols + i * size_of::<Symbol>()
    }
    pub fn map_start(&self) -> usize {
        self.base
            + self
                .headers
                .iter()
                .filter(|h| h.kind == LOAD)
                .map(|h| down(h.addr))
                .min()
                .unwrap_or(0)
    }
    pub fn install_debug(&self, value: usize) -> Result<()> {
        if let Some(index) = self.tags.iter().position(|t| t[0] == 21) {
            let addr = self.base
                + self
                    .headers
                    .iter()
                    .find(|h| h.kind == DYNAMIC)
                    .ok_or(BAD)?
                    .addr
                + 16 * index
                + 8;
            if !self.contains(addr, 8, 2) {
                return Err("DT_DEBUG outside writable data".into());
            }
            unsafe { ptr::write(addr as *mut usize, value) }
        }
        Ok(())
    }
    pub fn main(info: &startinfo::StartInfo) -> Result<Self> {
        let ph = info.aux(3).ok_or(BAD)? as usize;
        let count = info.aux(5).ok_or(BAD)? as usize;
        if ph == 0 || !ph.is_multiple_of(align_of::<Header>()) || count > 64 {
            return Err(BAD.into());
        }
        let headers = unsafe { core::slice::from_raw_parts(ph as *const Header, count) }.to_vec();
        let address = headers
            .iter()
            .find(|h| h.kind == 6)
            .map(|h| h.addr)
            .or_else(|| {
                headers
                    .iter()
                    .find(|h| h.kind == LOAD && h.offset == 0)
                    .map(|h| h.addr + 64)
            })
            .ok_or(BAD)?;
        let base = ph.checked_sub(address).ok_or(BAD)?;
        let path = string(info.aux(31).ok_or(BAD)? as *const u8)?;
        Self::new(1, path, (0, 0), base, headers, None)
    }

    pub fn program(path: String) -> Result<Program> {
        let (object, bytes) = Self::required(path, Mode::Program)?;
        let entry = usize::from_le_bytes(saeos_elf::field(&bytes, 24).ok_or(BAD)?);
        let offset = usize::from_le_bytes(saeos_elf::field(&bytes, 32).ok_or(BAD)?);
        let phnum = object.headers.len();
        // parse_headers already checked the entire table against the file.
        let end = offset + phnum * saeos_elf::PHENT;
        let segment = object
            .headers
            .iter()
            .find(|h| {
                h.kind == LOAD && h.size != 0 && h.offset <= offset && end <= h.offset + h.filesz
            })
            .ok_or("unmapped program headers")?;
        let phdr = object.base + segment.addr + (offset - segment.offset);
        let entry = object.base.checked_add(entry).ok_or(BAD)?;
        if !phdr.is_multiple_of(align_of::<Header>())
            || !object.contains(entry, 1, 1)
            || !object.headers.iter().any(|h| h.kind == saeos_elf::INTERP)
        {
            return Err("expected a dynamic executable".into());
        }
        Ok(Program {
            object,
            entry,
            phdr,
            phnum,
        })
    }

    pub fn inspect(path: String) -> Result<Self> {
        Self::required(path, Mode::Inspect).map(|(obj, _)| obj)
    }

    pub fn library(path: String, id: usize) -> Result<Option<Self>> {
        Ok(Self::map(path, id, Mode::Library)?.map(|(obj, _)| obj))
    }

    fn required(path: String, mode: Mode) -> Result<(Self, Vec<u8>)> {
        Self::map(path.clone(), 1, mode)?.ok_or_else(|| format!("cannot open {path}"))
    }

    // None means the file could not be read. Invalid ELF is always an error,
    // even for optional environment preloads.
    fn map(path: String, id: usize, mode: Mode) -> Result<Option<(Self, Vec<u8>)>> {
        let mut name = path.as_bytes().to_vec();
        name.push(0);
        let fd = call(2, name.as_ptr() as usize, 0, 0);
        if fd < 0 {
            return Ok(None);
        }
        let file = File(fd as usize);
        let mut stat = [0usize; 18];
        if call(5, file.0, stat.as_mut_ptr() as usize, 0) != 0 {
            return Ok(None);
        }
        if stat[6] < 64 || stat[6] > 512 * 1024 * 1024 {
            return Err(BAD.into());
        }
        let mut bytes = vec![0u8; stat[6].min(8192)];
        let n = call(0, file.0, bytes.as_mut_ptr() as usize, bytes.len());
        if n < 0 {
            return Ok(None);
        }
        let headers = parse_headers(bytes.get(..n as usize).ok_or(BAD)?)?;
        let executable = bytes[16..18] == [2, 0];
        if bytes[16..18] != [3, 0] && !(mode != Mode::Library && executable) {
            return Err("expected shared object".into());
        }
        let mut first = usize::MAX;
        let mut end = 0;
        for h in headers.iter().filter(|h| h.kind == LOAD && h.size != 0) {
            if h.filesz > h.size
                || h.offset.checked_add(h.filesz).is_none_or(|v| v > stat[6])
                || h.addr % PAGE != h.offset % PAGE
                || h.flags & 3 == 3
                || h.flags & 4 == 0
                || down(h.addr) < end
                || h.align > PAGE
                || !h.align.max(1).is_power_of_two()
            {
                return Err(BAD.into());
            }
            first = first.min(down(h.addr));
            end = h
                .addr
                .checked_add(h.size)
                .and_then(|v| v.checked_next_multiple_of(PAGE))
                .ok_or(BAD)?;
        }
        // Reserve ET_EXEC at its linked addresses without replacing the
        // loader, stack or any existing allocation. Only use MAP_FIXED
        // inside the reservation once we know the hint was honored.
        let fixed = executable && mode == Mode::Program;
        let hint = if fixed { first } else { 0 };
        if end == 0 || end - hint > 512 * 1024 * 1024 {
            return Err(BAD.into());
        }
        let size = end - hint;
        let address = syscall(9, [hint, size, 0, 0x22, usize::MAX, 0]);
        if address <= 0 {
            return Err("address reservation failed".into());
        }
        let mapping = Mapping(address as usize, size);
        if fixed && mapping.0 != hint {
            return Err("executable address range unavailable".into());
        }
        let base = mapping.0 - hint;
        for h in headers.iter().filter(|h| h.kind == LOAD && h.size != 0) {
            let start = base + down(h.addr);
            let prot = 1 | (h.flags as usize & 2) | ((h.flags as usize & 1) << 2);
            let limit = base + h.addr + h.size;
            let mut tail = start;
            if h.filesz != 0 {
                let data_end = base + h.addr + h.filesz;
                tail = data_end.next_multiple_of(PAGE);
                let zero = h.size > h.filesz && tail > data_end;
                let initial = if zero { 3 } else { prot };
                if syscall(
                    9,
                    [start, tail - start, initial, 0x12, file.0, down(h.offset)],
                ) as usize
                    != start
                {
                    return Err(format!("cannot map {path}"));
                }
                if zero {
                    unsafe { ptr::write_bytes(data_end as *mut u8, 0, tail - data_end) }
                    if call(10, start, tail - start, prot) != 0 {
                        return Err(BAD.into());
                    }
                }
            }
            if tail < limit && call(10, tail, limit - tail, prot) != 0 {
                return Err(BAD.into());
            }
        }
        let obj = Self::new(id, path, (stat[0], stat[1]), base, headers, Some(mapping))?;
        Ok(Some((obj, bytes)))
    }
    fn new(
        id: usize,
        path: String,
        identity: (usize, usize),
        base: usize,
        headers: Vec<Header>,
        mapping: Option<Mapping>,
    ) -> Result<Self> {
        let dynamic = headers
            .iter()
            .find(|h| h.kind == DYNAMIC)
            .ok_or("missing PT_DYNAMIC")?;
        let public = inspect::Public::new(&path, base, base.checked_add(dynamic.addr).ok_or(BAD)?)?;
        let mut obj = Self {
            public,
            id,
            path,
            identity,
            base,
            headers,
            _mapping: mapping,
            tags: Vec::new(),
            meta: Default::default(),
            preload: false,
            cached_scope: Vec::new(),
            scope_epoch: 0,
            deps: Vec::new(),
            bindings: Vec::new(),
            slots: Vec::new(),
            refs: 0,
            pins: 0,
            tls_offset: 0,
            initialized: false,
        };
        let dynhdr = obj
            .headers
            .iter()
            .find(|h| h.kind == DYNAMIC)
            .ok_or("missing PT_DYNAMIC")?;
        let entries = obj.table::<[usize; 2]>(dynhdr.addr, dynhdr.filesz)?;
        let end = entries.iter().position(|e| e[0] == 0).ok_or(BAD)?;
        obj.tags = entries[..end].to_vec();
        if obj.tag(11) != 24 || obj.tag(10) == 0 || obj.tag(5) == 0 || obj.tag(6) == 0 {
            return Err(BAD.into());
        }
        if obj.tags.iter().any(|e| matches!(e[0], 17 | 22 | 36)) || obj.tag(30) & 4 != 0 {
            return Err("unsupported dynamic format or text relocation".into());
        }
        if let Some(h) = obj.tls()
            && (h.filesz > h.size
                || h.size > 1 << 28
                || !h.align.max(1).is_power_of_two()
                || h.align > 1 << 20
                || (h.filesz != 0
                    && !obj.contains(base.checked_add(h.addr).ok_or(BAD)?, h.filesz, 4)))
        {
            return Err("invalid TLS template".into());
        }
        for tag in [12, 13] {
            if obj.tag(tag) != 0 && !obj.contains(base.checked_add(obj.tag(tag)).ok_or(BAD)?, 1, 1)
            {
                return Err("invalid DT_INIT or DT_FINI".into());
            }
        }
        for (tag, size) in [(25, 27), (26, 28), (32, 33)] {
            obj.table::<usize>(obj.tag(tag), obj.tag(size))?;
        }
        obj.parse_metadata()?;
        Ok(obj)
    }
    pub fn bind_now(&self) -> bool {
        self.tags.iter().any(|e| e[0] == 24)
            || self.tag(30) & 8 != 0
            || self.tag(0x6ffffffb) & 1 != 0
    }
    pub fn overlaps_relro(&self, offset: usize, size: usize) -> Result<bool> {
        let end = offset.checked_add(size).ok_or(BAD)?;
        for h in self
            .headers
            .iter()
            .filter(|h| h.kind == RELRO && h.size != 0)
        {
            let limit = h
                .addr
                .checked_add(h.size)
                .and_then(|v| v.checked_next_multiple_of(PAGE))
                .ok_or(BAD)?;
            if offset < limit && end > down(h.addr) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub fn seal(&self) -> Result<()> {
        protect(self.base, &self.headers)
    }
    pub fn tls(&self) -> Option<Header> {
        self.headers
            .iter()
            .find(|h| h.kind == TLS && h.size > 0)
            .copied()
    }
    pub fn interpreter_path(&self) -> Option<&str> {
        let header = self
            .headers
            .iter()
            .find(|h| h.kind == saeos_elf::INTERP && h.filesz > 0)?;
        let bytes = self.table::<u8>(header.addr, header.filesz).ok()?;
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        core::str::from_utf8(&bytes[..end]).ok()
    }
    pub fn contains(&self, p: usize, n: usize, flags: u32) -> bool {
        self.headers.iter().any(|h| {
            h.kind == LOAD
                && h.size > 0
                && h.flags & flags == flags
                && p >= self.base + h.addr
                && p.checked_add(n)
                    .is_some_and(|end| end <= self.base + h.addr + h.size)
        })
    }
    pub fn table<T: ElfRecord>(&self, offset: usize, size: usize) -> Result<&[T]> {
        if size == 0 {
            return Ok(&[]);
        }
        let address = self.base.checked_add(offset).ok_or(BAD)?;
        if !self.contains(address, size, 4)
            || !address.is_multiple_of(align_of::<T>())
            || !size.is_multiple_of(size_of::<T>())
        {
            return Err(BAD.into());
        }
        Ok(unsafe { core::slice::from_raw_parts(address as *const T, size / size_of::<T>()) })
    }
    fn item<T: ElfRecord>(&self, offset: usize, index: usize) -> Result<T> {
        let addr = index
            .checked_mul(size_of::<T>())
            .and_then(|i| offset.checked_add(i))
            .ok_or(BAD)?;
        Ok(self.table::<T>(addr, size_of::<T>())?[0])
    }
    pub fn tag(&self, tag: usize) -> usize {
        self.tags.iter().find(|e| e[0] == tag).map_or(0, |e| e[1])
    }
    pub fn text(&self, offset: usize) -> Result<&str> {
        let bytes = self
            .table::<u8>(self.meta.strings, self.meta.bytes)?
            .get(offset..)
            .ok_or(BAD)?;
        CStr::from_bytes_until_nul(bytes)
            .map_err(|_| BAD)?
            .to_str()
            .map_err(|_| BAD.into())
    }
    pub fn dynamic_dependencies(&self) -> impl DoubleEndedIterator<Item = usize> + '_ {
        self.tags.iter().filter(|e| e[0] == 1).map(|e| e[1])
    }
    pub fn needed(&self) -> Result<Vec<String>> {
        self.tags
            .iter()
            .filter(|e| e[0] == 1)
            .map(|e| self.text(e[1]).map(String::from))
            .collect()
    }
    pub fn symbol(&self, index: usize) -> Result<Symbol> {
        if index >= self.meta.count {
            return Err(BAD.into());
        }
        self.item(self.meta.symbols, index)
    }
    pub fn find(
        &self,
        q: &Query,
        relocation: bool,
        debug: &debug::Debug,
    ) -> Result<Option<(usize, Symbol)>> {
        let h = &self.meta.hash;
        if h.gnu {
            let word = self.item::<usize>(h.bloom, ((q.gnu / 64) & (h.words - 1)) as usize)?;
            let mask = (1usize << (q.gnu % 64)) | (1usize << ((q.gnu >> h.shift) % 64));
            if word & mask != mask {
                debug.bloom.set(debug.bloom.get() + 1);
                return Ok(None);
            }
        }
        let hash = if h.gnu { q.gnu } else { q.sysv };
        let mut index = self.item::<u32>(h.buckets, (hash % h.count) as usize)?;
        for _ in 0..self.meta.count {
            if index == 0 {
                return Ok(None);
            }
            if index as usize >= self.meta.count {
                return Err(BAD.into());
            }
            let chain =
                self.item::<u32>(h.chains, index.checked_sub(h.first).ok_or(BAD)? as usize)?;
            debug.candidates.set(debug.candidates.get() + 1);
            if !h.gnu || chain | 1 == hash | 1 {
                let sym = self.symbol(index as usize)?;
                if sym.section != 0
                    && sym.info >> 4 != 0
                    && matches!(sym.other & 3, 0 | 3)
                    && self.text(sym.name as usize)? == q.name
                {
                    let (raw, offered, hash) = self.version(index as usize)?;
                    debug.comparisons.set(debug.comparisons.get() + 1);
                    if (hash.is_none() || q.version_hash.is_none() || hash == q.version_hash)
                        && saeos_elf::version::matches(
                            raw,
                            q.requested,
                            offered,
                            relocation && self.preload,
                        )
                    {
                        if q.requested.is_some() {
                            debug.log(
                                debug::VERSIONS,
                                format_args!(
                                    "versions: {} requested={} selected={} in {}",
                                    q.name,
                                    q.requested.unwrap_or(""),
                                    offered.unwrap_or("unversioned"),
                                    self.path
                                ),
                            );
                        }
                        return Ok(Some((index as usize, sym)));
                    }
                    debug.mismatches.set(debug.mismatches.get() + 1);
                }
            }
            if !h.gnu {
                index = chain
            } else if chain & 1 != 0 {
                return Ok(None);
            } else {
                index += 1
            }
        }
        Err(BAD.into())
    }
    pub fn array(&self, tag: usize, size: usize) -> Vec<usize> {
        self.table::<usize>(self.tag(tag), self.tag(size))
            .unwrap_or_default()
            .to_vec()
    }
    pub fn callbacks(&self, init: bool) -> Vec<usize> {
        let (func, arr, len) = if init { (12, 25, 27) } else { (13, 26, 28) };
        let mut calls = self.array(arr, len);
        if self.tag(func) != 0 {
            calls.insert(0, self.base + self.tag(func))
        }
        if !init {
            calls.reverse()
        }
        calls
    }
}
