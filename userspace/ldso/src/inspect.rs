//! Public records are independently allocated. Vec<Object> may move while a
//! debugger holds a link_map pointer, or while an iterator callback opens a DSO.
use super::*;
use alloc::ffi::CString;
use core::cell::{OnceCell, UnsafeCell};
use object::Object;
use saeos_elf::link::*;

pub struct Public {
    map: Box<UnsafeCell<LinkMap>>,
    name: CString,
    index: OnceCell<Vec<(usize, usize, usize, bool)>>,
    pub cookies: Vec<audit::Cookie>,
}
impl Public {
    pub fn new(path: &str, base: usize, dynamic: usize) -> Result<Self> {
        let name = CString::new(path).map_err(|_| "invalid object path")?;
        let map = Box::new(UnsafeCell::new(LinkMap {
            addr: base,
            name: name.as_ptr() as usize,
            dynamic,
            ..Default::default()
        }));
        Ok(Self {
            map,
            name,
            index: OnceCell::new(),
            cookies: Vec::new(),
        })
    }
    pub fn map(&self) -> usize {
        self.map.get() as usize
    }
    fn name(&self) -> usize {
        self.name.as_ptr() as usize
    }
}

#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn _dl_debug_state() {
    // Give GDB an actual instruction and prevent motion of graph writes.
    unsafe { asm!("nop", options(nostack, preserves_flags)) }
}

impl State {
    pub fn images(&self) -> impl Iterator<Item = &Object> {
        self.objects
            .iter()
            .take(1)
            .chain(self.interpreter.as_deref())
            .chain(self.vdso.as_deref())
            .chain(self.objects.iter().skip(1))
    }
    pub fn prepare_debug(&mut self, main: &Object, base: usize, vdso: Option<usize>) -> Result<()> {
        self.interpreter = Some(Box::new(Object::interpreter(base)?));
        if let Some(vdso_base) = vdso.filter(|&v| v != 0) {
            self.vdso = Some(Box::new(Object::vdso(vdso_base)?));
        }
        *self.rendezvous = Rendezvous {
            version: 1,
            next: 0,
            map: 0,
            brk: _dl_debug_state as *const () as usize,
            state: 0,
            base,
        };
        main.install_debug((&raw mut *self.rendezvous) as usize)
    }
    pub fn transition(&mut self, phase: i32) {
        if !self.auditor {
            unsafe { ptr::write_volatile(&raw mut self.rendezvous.state, phase) }
            _dl_debug_state()
        }
    }
    pub fn publish_maps(&mut self) {
        let mut prev = 0usize;
        let mut head = 0;
        let mut count = 0usize;
        for o in self.images() {
            let p = o.public.map();
            if head == 0 {
                head = p
            }
            // Only these two words change after publication. The loader lock
            // serializes updates; external debuggers stop at the rendezvous.
            unsafe {
                (*(p as *mut LinkMap)).prev = prev;
                (*(p as *mut LinkMap)).next = 0;
                if prev != 0 {
                    (*(prev as *mut LinkMap)).next = p;
                }
            }
            prev = p;
            count += 1;
        }
        let before = self.adds - self.subs;
        self.adds += count.saturating_sub(before);
        self.subs += before.saturating_sub(count);
        self.rendezvous.map = head;
        self.transition(CONSISTENT);
    }
}

fn reverse(o: &Object, address: usize, debug: &debug::Debug) -> Result<(usize, usize, usize)> {
    let entries = o.public.index.get_or_try_init(|| -> Result<_> {
        let mut entries = Vec::new();
        for i in 1..o.symbol_count() {
            let s = o.symbol(i)?;
            if s.section == 0
                || s.info >> 4 == 0
                || !matches!(s.other & 3, 0 | 3)
                || !matches!(s.info & 15, 0..=2)
                || s.name == 0
            {
                continue;
            }
            let (raw, _, _) = o.version(i)?;
            if raw == 0 {
                continue;
            }
            let start = if s.section == 0xfff1 {
                s.value
            } else {
                o.base.wrapping_add(s.value)
            };
            if o.contains(start, s.size.max(1), 0) {
                entries.push((start, s.size.max(1), i, raw & 0x8000 == 0))
            }
        }
        entries.sort_unstable_by_key(|e| (e.0, e.3));
        debug.indexes.set(debug.indexes.get() + 1);
        Ok(entries)
    })?;
    for &(start, size, i, _) in entries[..entries.partition_point(|v| v.0 <= address)]
        .iter()
        .rev()
    {
        if address - start < size {
            let s = o.symbol(i)?;
            return Ok((
                o.text(s.name as usize)?.as_ptr() as usize,
                start,
                o.symbol_ptr(i),
            ));
        }
    }
    Ok((0, 0, 0))
}

pub extern "C" fn address(a: usize, out: *mut usize, extra: *mut usize, flag: i32) -> i32 {
    if out.is_null() {
        return 0;
    }
    let mut g = Guard::lock();
    let _target = namespace::address(&mut g, a);
    let state = g.state();
    state.debug.inspections += 1;
    let Some(o) = state.images().find(|o| o.contains(a, 1, 0)) else {
        return 0;
    };
    let (name, start, sym) = reverse(o, a, &state.debug).unwrap_or_default();
    unsafe {
        out.cast::<[usize; 4]>()
            .write([o.public.name(), o.map_start(), name, start]);
        if !extra.is_null() {
            extra.write(if flag == 2 { o.public.map() } else { sym });
        }
    }
    1
}
pub extern "C" fn info(handle: usize, request: i32, out: *mut usize, error: *mut u8) -> i32 {
    let mut g = Guard::lock();
    let _target = namespace::handle(&mut g, handle);
    let state = g.state();
    state.debug.inspections += 1;
    let result = (|| -> Result<i32> {
        if out.is_null() {
            return Err("null dlinfo output".into());
        }
        let scope = handle == state.global_handle && state.global_refs > 0;
        let handle = if scope { state.objects[0].id } else { handle };
        let obj = state
            .objects
            .iter()
            .find(|o| o.id == handle && (scope || handle == 1 || o.refs > 0))
            .ok_or("invalid dlinfo handle")?;
        let value = match request {
            1 => state.namespace,
            2 => obj.public.map(),
            6 => {
                let origin = obj
                    .path
                    .rsplit_once('/')
                    .map_or(".", |p| if p.0.is_empty() { "/" } else { p.0 });
                unsafe {
                    ptr::copy_nonoverlapping(origin.as_ptr(), out.cast(), origin.len());
                    out.cast::<u8>().add(origin.len()).write(0);
                }
                return Ok(0);
            }
            9 => {
                if obj.tls().is_some() {
                    obj.id
                } else {
                    0
                }
            }
            10 => tls::peek(obj),
            11 => obj.headers.as_ptr() as usize,
            _ => return Err("unsupported dlinfo request".into()),
        };
        unsafe { out.write(value) }
        Ok(if request == 11 {
            obj.headers.len() as i32
        } else {
            0
        })
    })();
    match result {
        Ok(v) => v,
        Err(e) => {
            report::<()>(Err(e), error);
            -1
        }
    }
}

pub extern "C" fn iterate(cb: IteratorFn, data: usize) -> i32 {
    let mut guard = Guard::lock();
    let s = guard.state();
    s.debug.inspections += 1;
    let snapshot: Vec<_> = s
        .images()
        .map(|o| {
            (
                o.id,
                PhdrInfo {
                    addr: o.base,
                    name: if o.id == 1 {
                        c"".as_ptr() as usize
                    } else {
                        o.public.name()
                    },
                    headers: o.headers.as_ptr() as usize,
                    count: o.headers.len() as u16,
                    adds: s.adds as u64,
                    subs: s.subs as u64,
                    module: if o.tls().is_some() { o.id } else { 0 },
                    data: tls::peek(o),
                },
            )
        })
        .collect();
    for o in &mut s.objects {
        o.pins += 1
    }
    drop(guard);
    let mut result = 0;
    for (_, mut record) in snapshot.iter().copied() {
        result = cb(&mut record, size_of::<PhdrInfo>(), data);
        if result != 0 {
            break;
        }
    }
    let mut guard = Guard::lock();
    let state = guard.state();
    let mut release = false;
    for (id, _) in snapshot {
        if id == 0 {
            continue;
        }
        let o = state.get_mut(id);
        o.pins -= 1;
        release |= o.pins == 0 && o.refs == 0;
    }
    if release && !state.auditor {
        collect(false)
    }
    result
}
