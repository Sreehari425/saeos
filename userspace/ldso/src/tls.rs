//! Variant II with a sparse DTV in the second TCB word. Module IDs
//! never repeat, so a stale block cannot alias a reloaded template.
use super::*;
struct Block {
    module: usize,
    base: usize,
    size: usize,
    data: usize,
}
impl Drop for Block {
    fn drop(&mut self) {
        call(11, self.base, self.size, 0);
    }
}
#[derive(Default)]
struct Dtv {
    generation: usize,
    blocks: Vec<Block>,
}

pub extern "C" fn current() -> usize {
    let tp;
    unsafe { asm!("mov {}, fs:[0]",out(reg)tp,options(nostack,readonly)) }
    tp
}
pub extern "C" fn allocate(mapping: *mut u64) -> usize {
    let _guard = Guard::lock();
    let state = unsafe { &*STATE };
    let align = state.align.max(4096);
    let size = state.static_size + RESERVE + align + 64;
    let base = anonymous(size, 3);
    if base == 0 {
        return 0;
    }
    let tp = (base + state.static_size + RESERVE).next_multiple_of(align);
    unsafe {
        *(tp as *mut usize) = tp;
        if !mapping.is_null() {
            *mapping = base as u64;
            *mapping.add(1) = size as u64
        }
        register(tp);
        populate(&state.objects, tp);
        for p in namespace::graphs() {
            populate(&(*p).objects, tp);
        }
        for auditor in &state.audit.modules {
            populate(&auditor.state().objects, tp);
        }
    }
    tp
}
pub unsafe fn populate(objects: &[object::Object], tp: usize) {
    unsafe {
        for obj in objects {
            if obj.tls_offset != 0 {
                let h = obj.tls().unwrap();
                ptr::copy_nonoverlapping(
                    (obj.base + h.addr) as *const u8,
                    (tp - obj.tls_offset) as *mut u8,
                    h.filesz,
                );
            }
        }
    }
}
pub fn peek(o: &object::Object) -> usize {
    if o.tls().is_none() {
        return 0;
    }
    let tp = current();
    if o.tls_offset != 0 {
        return tp - o.tls_offset;
    }
    let p = unsafe { *((tp + 8) as *const *const Dtv) };
    if p.is_null() {
        return 0;
    }
    unsafe { &*p }
        .blocks
        .iter()
        .find(|b| b.module == o.id)
        .map_or(0, |b| b.data)
}
pub extern "C" fn release(tp: usize) {
    let _guard = Guard::lock();
    unsafe { unsafe_threads().retain(|t| *t != tp) }
    let dtv = unsafe { ptr::replace((tp + 8) as *mut *mut Dtv, ptr::null_mut()) };
    if !dtv.is_null() {
        unsafe { drop(Box::from_raw(dtv)) }
    }
}
pub extern "C" fn address(module: usize, offset: usize) -> usize {
    let mut guard = Guard::lock();
    let _ctx = namespace::handle(&mut guard, module);
    let state = guard.state();
    let obj = state.get(module);
    let tp = current();
    if obj.tls_offset != 0 {
        return (tp - obj.tls_offset).wrapping_add(offset);
    }
    let slot = unsafe { &mut *((tp + 8) as *mut *mut Dtv) };
    if slot.is_null() {
        *slot = Box::into_raw(Box::default())
    }
    let dtv = unsafe { &mut **slot };
    let epoch = EPOCH.load(Ordering::Relaxed);
    if dtv.generation != epoch {
        dtv.blocks.retain(|b| {
            core::iter::once(unsafe { STATE })
                .chain(namespace::graphs())
                .any(|p| unsafe { (*p).objects.iter().any(|o| o.id == b.module) })
        });
        dtv.generation = epoch;
    }
    if let Some(b) = dtv.blocks.iter().find(|b| b.module == module) {
        return b.data.wrapping_add(offset);
    }
    let h = obj.tls().unwrap_or_else(|| fatal("bad TLS module"));
    let size = h.size + h.align;
    let base = anonymous(size, 3);
    if base == 0 {
        fatal("TLS allocation failed")
    }
    let data = base.next_multiple_of(h.align.max(1));
    unsafe { ptr::copy_nonoverlapping((obj.base + h.addr) as *const u8, data as *mut u8, h.filesz) }
    dtv.blocks.push(Block {
        module,
        base,
        size,
        data,
    });
    data.wrapping_add(offset)
}

pub const RESERVE: usize = 256 * 1024;
pub static PEAK: AtomicUsize = AtomicUsize::new(0);
static EPOCH: AtomicUsize = AtomicUsize::new(1);
// The loader lock serializes registration with template publication. Ranges
// are measured downwards from FS, following the immutable startup templates.
static mut THREADS: Vec<usize> = Vec::new();
static mut RANGES: Vec<(usize, usize)> = Vec::new();
pub fn changed() {
    EPOCH.fetch_add(1, Ordering::Relaxed);
}
pub unsafe fn register(tp: usize) {
    unsafe { unsafe_threads().push(tp) }
}
pub fn reserve(o: &mut object::Object) -> Result<()> {
    let h = o.tls().ok_or("missing static TLS template")?;
    let align = h.align.max(1);
    if align > 4096 {
        return Err("unsupported late TLS alignment".into());
    }
    let base = unsafe { (*STATE).static_size };
    let ranges = unsafe { unsafe_ranges() };
    let (index, end) = ldso::static_slot(base, RESERVE, h.size, align, ranges)
        .ok_or("namespace TLS reserve exhausted")?;
    ranges.insert(index, (end - h.size, end));
    PEAK.fetch_max(end - base, Ordering::Relaxed);
    o.tls_offset = end;
    Ok(())
}
pub fn install(objects: &[object::Object]) {
    unsafe {
        for &tp in unsafe_threads().iter() {
            for o in objects.iter().filter(|o| o.tls_offset != 0) {
                let h = o.tls().unwrap();
                ptr::write_bytes((tp - o.tls_offset) as *mut u8, 0, h.size);
            }
            populate(objects, tp);
        }
    }
}
pub fn retire(o: &object::Object) {
    if o.tls_offset != 0 {
        unsafe { (unsafe_ranges()).retain(|&(_, end)| end != o.tls_offset) }
    }
    changed()
}

// SAFETY: callers hold the process loader lock, and never retain these
// references over a call into application code.
unsafe fn unsafe_threads() -> &'static mut Vec<usize> {
    unsafe { (&raw mut THREADS).as_mut().unwrap() }
}
unsafe fn unsafe_ranges() -> &'static mut Vec<(usize, usize)> {
    unsafe { (&raw mut RANGES).as_mut().unwrap() }
}
