//! All registry access occurs under Guard. A namespace's address is also the
//! context stored by its private libc. Never move a published State.
use super::*;
use core::sync::atomic::AtomicPtr;
use saeos_elf::link::{NamespaceFn, ThreadServices};

pub type Start = extern "C" fn(*mut u64, usize, *const Runtime);
pub static mut STACK: *mut u64 = ptr::null_mut();
static SERVICES: AtomicPtr<ThreadServices> = AtomicPtr::new(ptr::null_mut());
pub extern "C" fn own_exit(pc: usize) {
    let mut g = Guard::lock();
    let _ctx = address(&mut g, pc);
    let s = g.state();
    if let Some(o) = s.objects.iter().find(|o| o.contains(pc, 1, 1))
        && !s.exit_owners.contains(&o.id)
    {
        s.exit_owners.push(o.id);
    }
}
pub extern "C" fn services(p: *const ThreadServices) -> *const ThreadServices {
    if !p.is_null() {
        SERVICES.store(p.cast_mut(), Ordering::Release)
    }
    SERVICES.load(Ordering::Acquire)
}
const MAX: usize = 16;
static mut PUBLIC: [*mut State; MAX] = [ptr::null_mut(); MAX];
static COUNT: AtomicUsize = AtomicUsize::new(0);
static HIGH: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicUsize = AtomicUsize::new(2);
static SERIAL: AtomicUsize = AtomicUsize::new(1);
static CREATED_NS: AtomicUsize = AtomicUsize::new(0);
static CLOSED_NS: AtomicUsize = AtomicUsize::new(0);
pub fn token() -> usize {
    NEXT.fetch_add(1, Ordering::Relaxed)
}
pub fn graphs() -> impl Iterator<Item = *mut State> {
    unsafe { PUBLIC }.into_iter().filter(|p| !p.is_null())
}
fn all() -> impl Iterator<Item = *mut State> {
    core::iter::once(unsafe { STATE }).chain(graphs())
}
fn locate(test: impl Fn(&State) -> bool) -> Option<*mut State> {
    all().find(|&p| unsafe { test(&*p) })
}
pub struct Context(*mut State);
impl Context {
    fn select(target: *mut State) -> Self {
        let slot = (tls::current() + 16) as *mut *mut State;
        Self(unsafe { slot.replace(target) })
    }
}
impl Drop for Context {
    fn drop(&mut self) {
        unsafe { *((tls::current() + 16) as *mut *mut State) = self.0 }
    }
}
pub fn handle(g: &mut Guard, h: usize) -> Option<Context> {
    if h == 0 || h == usize::MAX || COUNT.load(Ordering::Relaxed) == 0 || g.state().auditor {
        return None;
    }
    locate(|s| s.global_handle == h || s.objects.iter().any(|o| o.id == h)).map(Context::select)
}
pub fn address(g: &mut Guard, a: usize) -> Option<Context> {
    if COUNT.load(Ordering::Relaxed) == 0 || g.state().auditor {
        return None;
    }
    locate(|s| s.images().any(|o| o.contains(a, 1, 0))).map(Context::select)
}

fn chain() {
    let mut tail = unsafe { &mut *(*STATE).rendezvous };
    tail.version = 2;
    for p in graphs() {
        let next = unsafe { &mut *(*p).rendezvous };
        tail.next = next as *mut _ as usize;
        tail = next;
    }
    tail.next = 0;
}

pub extern "C" fn open(
    id: isize,
    path: *const u8,
    flags: i32,
    caller: usize,
    error: *mut u8,
) -> usize {
    let mut g = Guard::lock();
    let result = (|| -> Result<usize> {
        if g.state().auditor {
            return Err("dlopen from auditor unsupported".into());
        }
        if flags & !259 != 0 || !matches!(flags & 3, 1 | 2) {
            return Err("invalid dlopen flags".into());
        }
        if id == -1 {
            let path = string(path)?;
            return create(path, flags, caller);
        }
        let p = if id == 0 {
            unsafe { STATE }
        } else {
            locate(|s| s.namespace == id as usize).ok_or("invalid namespace")?
        };
        let _context = Context::select(p);
        if g.state().retiring {
            return Err("namespace retiring".into());
        }
        if path.is_null() {
            let s = g.state();
            if flags & 2 != 0 {
                let root = s.objects[0].id;
                s.promote(root)?
            }
            if s.public {
                s.global_refs += 1
            }
            return Ok(s.global_handle);
        }
        let root = g.state().open(string(path)?, flags, caller)?;
        initialize();
        Ok(root)
    })();
    report(result, error)
}
fn create(path: String, flags: i32, caller: usize) -> Result<usize> {
    let slot = unsafe { PUBLIC }
        .iter()
        .position(|p| p.is_null())
        .ok_or("namespace capacity exhausted")?;
    let base = unsafe { &*STATE };
    let start = base.debug.time();
    let mut s = Box::new(State::new());
    s.public = true;
    s.preinitialized = true;
    s.namespace = SERIAL.fetch_add(1, Ordering::Relaxed);
    s.global_handle = token();
    s.search = base.search.clone();
    s.policy = base.policy;
    s.debug.mask = base.debug.mask;
    s.audit.modules = base.audit.modules.clone();
    s.audit.lmid = s.namespace;
    s.rendezvous.version = 2;
    s.rendezvous.brk = base.rendezvous.brk;
    s.rendezvous.base = base.rendezvous.base;
    audit::ENABLED.store(true, Ordering::Release);
    let p = Box::into_raw(s);
    let _ctx = Context::select(p);
    let s = unsafe { &mut *p };
    let root = match s.open(path, flags, caller) {
        Ok(id) => id,
        Err(e) => {
            unsafe { drop(Box::from_raw(p)) };
            return Err(e);
        }
    };
    unsafe {
        (*STATE).transition(1);
        PUBLIC[slot] = p;
    }
    let live = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    HIGH.fetch_max(live, Ordering::Relaxed);
    chain();
    unsafe { (*STATE).transition(0) }
    s.debug.log(
        debug::NAMESPACES,
        format_args!(
            "namespaces: created id={} root={} loaded={}",
            s.namespace,
            s.objects[0].path,
            s.objects.len()
        ),
    );
    CREATED_NS.fetch_add(
        s.debug.time().saturating_sub(start) as usize,
        Ordering::Relaxed,
    );
    initialize();
    Ok(root)
}

impl State {
    pub fn prepare_private(&mut self, first: usize, scope: &[usize]) -> Result<()> {
        let mut fixed = Vec::new();
        for o in &self.objects[first..] {
            if o.tag(14) != 0 && o.text(o.tag(14))? == "libc.so.1" {
                if self.private_start.is_some() || !self.capability("SAEOS_RUNTIME_5") {
                    return Err("namespace requires ABI 5 libc".into());
                }
                let f = audit::function(o, "__saeos_dynamic_start")?
                    .ok_or("missing private libc startup")?;
                self.private_start = Some(unsafe { core::mem::transmute::<usize, Start>(f) });
            }
            for r in o.table::<object::Rela>(o.tag(7), o.tag(8))? {
                if r.info as u32 != 18 {
                    continue;
                }
                let i = r.info >> 32;
                let sym = o.symbol(i)?;
                let owner = if i == 0 || sym.info >> 4 == 0 || sym.other & 3 != 0 {
                    o.id
                } else {
                    self.find(scope, o.text(sym.name as usize)?, 0, o.version(i)?.1, true)?
                        .ok_or("unresolved initial-exec TLS")?
                        .0
                };
                if !fixed.contains(&owner) {
                    fixed.push(owner)
                }
            }
        }
        for id in fixed {
            if self.get(id).tls_offset == 0 {
                if !self.objects[first..].iter().any(|o| o.id == id) {
                    return Err("cannot promote live dynamic TLS".into());
                }
                tls::reserve(self.get_mut(id))?;
            }
        }
        Ok(())
    }
    pub fn activate(&mut self, first: usize, previous: Option<Start>) {
        if !self.public {
            return;
        }
        tls::install(&self.objects[first..]);
        if previous.is_none()
            && let Some(start) = self.private_start
        {
            for o in &mut self.objects[first..] {
                if o.tag(14) != 0 && o.text(o.tag(14)) == Ok("libc.so.1") {
                    o.pins += 1;
                    self.libc_id = o.id
                }
            }
            start(unsafe { STACK }, 0, &API5.prefix.prefix.base);
        }
    }
    fn needed(&self) -> bool {
        self.global_refs > 0
            || self
                .objects
                .iter()
                .any(|o| o.refs > 0 || o.pins > usize::from(o.id == self.libc_id))
    }
}

pub fn collect(g: &mut Guard, all: bool) {
    if g.state().collecting {
        return;
    }
    g.state().collecting = true;
    let start = g.state().debug.time();
    loop {
        if !g.state().retiring && (all || !g.state().needed()) {
            g.state().retiring = true;
            if let Some(end) = g.state().private_start {
                // Drain callbacks while every dependency is still initialized.
                end(ptr::null_mut(), 0, ptr::null());
            }
        }
        let retiring = g.state().retiring;
        let Some((id, functions)) = g.state().next_finalizer(retiring) else {
            break;
        };
        invoke(functions);
        g.state().get_mut(id).pins -= 1;
    }
    if !g.state().retiring {
        g.state().sweep();
        g.state().collecting = false;
        return;
    }
    let s = g.state();
    s.debug.log(
        debug::NAMESPACES,
        format_args!("namespaces: retiring id={}", s.namespace),
    );
    if let Some(end) = s.private_start {
        end(ptr::null_mut(), 0, &API5.prefix.prefix.base)
    }
    let s = g.state();
    s.audit.activity(&s.objects[0], 2, &s.debug);
    for o in s.objects.iter().rev() {
        s.audit.close(o, &s.debug)
    }
    s.audit.activity(&s.objects[0], 0, &s.debug);
    for o in &s.objects {
        tls::retire(o)
    }
    let p = s as *mut State;
    let slot = unsafe { PUBLIC }.iter().position(|&q| q == p).unwrap();
    unsafe {
        (*STATE).transition(2);
        PUBLIC[slot] = ptr::null_mut()
    }
    chain();
    COUNT.fetch_sub(1, Ordering::Relaxed);
    unsafe { (*STATE).transition(0) }
    s.debug.log(
        debug::NAMESPACES,
        format_args!("namespaces: destroyed id={}", s.namespace),
    );
    s.debug.log(
        debug::STATISTICS,
        format_args!(
            "namespace: id={} maps={} handles={} pins={} tls={} live_allocations={}",
            s.namespace,
            s.objects.len(),
            s.objects.iter().map(|o| o.refs).sum::<usize>(),
            s.objects.iter().map(|o| o.pins).sum::<usize>(),
            s.objects
                .iter()
                .filter_map(|o| o.tls())
                .map(|h| h.size)
                .sum::<usize>(),
            live_allocations()
        ),
    );
    s.audit.summary(s);
    s.debug.summary("namespace", &s.objects);
    unsafe { drop(Box::from_raw(p)) }
    CLOSED_NS.fetch_add(
        unsafe { (*STATE).debug.time() }.saturating_sub(start) as usize,
        Ordering::Relaxed,
    );
}
pub fn finish() {
    let mut guard = Guard::lock();
    while let Some(p) = graphs().max_by_key(|&p| unsafe { (*p).namespace }) {
        let _ctx = Context::select(p);
        collect(&mut guard, true)
    }
    guard.state().debug.log(
        debug::STATISTICS,
        format_args!(
            "namespace-stats: live={} peak={} create_ns={} destroy_ns={} tls_peak={}",
            COUNT.load(Ordering::Relaxed),
            HIGH.load(Ordering::Relaxed),
            CREATED_NS.load(Ordering::Relaxed),
            CLOSED_NS.load(Ordering::Relaxed),
            tls::PEAK.load(Ordering::Relaxed)
        ),
    );
}

pub extern "C" fn enumerate(cb: NamespaceFn, data: usize) -> i32 {
    let mut g = Guard::lock();
    if g.state().auditor {
        return -1;
    }
    let snapshot: Vec<_> = all()
        .map(|p| {
            let s = unsafe { &mut *p };
            let ids: Vec<_> = s
                .objects
                .iter_mut()
                .map(|o| {
                    o.pins += 1;
                    o.id
                })
                .collect();
            (p, s.namespace, s.rendezvous.map, ids)
        })
        .collect();
    let mut result = 0;
    for (_, id, head, _) in &snapshot {
        result = cb(*id, *head, data);
        if result != 0 {
            break;
        }
    }
    for (p, _, _, ids) in snapshot {
        let _ctx = Context::select(p);
        for id in ids {
            g.state().get_mut(id).pins -= 1
        }
        super::collect(false);
    }
    result
}
