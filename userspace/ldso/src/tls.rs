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
    let mut guard = Guard::lock();
    let state = guard.state();
    let size = state.static_size + state.align + 64;
    let base = anonymous(size, 3);
    if base == 0 {
        return 0;
    }
    let tp = (base + state.static_size).next_multiple_of(state.align);
    unsafe {
        *(tp as *mut usize) = tp;
        if !mapping.is_null() {
            *mapping = base as u64;
            *mapping.add(1) = size as u64
        }
        populate(&state.objects, tp);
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
    let dtv = unsafe { ptr::replace((tp + 8) as *mut *mut Dtv, ptr::null_mut()) };
    if !dtv.is_null() {
        unsafe { drop(Box::from_raw(dtv)) }
    }
}
pub extern "C" fn address(module: usize, offset: usize) -> usize {
    let mut guard = Guard::lock();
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
    if dtv.generation != state.generation {
        dtv.blocks
            .retain(|b| state.objects.iter().any(|o| o.id == b.module));
        dtv.generation = state.generation;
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
