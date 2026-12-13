//! Auditors are pinned, eager graphs. Their callbacks run with the third
//! TCB word selecting a private loader state. No application State access
//! is needed by the auditor's libc, even during process bootstrap.
use super::*;
use core::cell::{Cell, UnsafeCell};
use object::{Object, Symbol};
use saeos_elf::link::*;

pub static ENABLED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const RESERVE: usize = 16 << 20;
const ALIGN: usize = 1 << 20;
pub fn active(default: *mut State) -> *mut State {
    if ENABLED.load(Ordering::Relaxed) {
        let p = unsafe { *((tls::current() + 16) as *const *mut State) };
        if !p.is_null() {
            return p;
        }
    }
    default
}

#[derive(Default)]
pub struct Registry {
    pub lmid: usize,
    pub requests: Vec<(String, bool)>,
    pub modules: Vec<alloc::rc::Rc<Module>>,
    rejected: usize,
    bootstrap_ns: u64,
    callback_ns: Cell<u64>,
    opens: Cell<usize>,
    closes: Cell<usize>,
    searches: Cell<usize>,
    paths: Cell<usize>,
    bindings: Cell<usize>,
    redirects: Cell<usize>,
    pub suppressed: Cell<usize>,
}
pub struct Cookie {
    word: UnsafeCell<usize>,
    flags: u32,
}

type Version = extern "C" fn(u32) -> u32;
type Open = extern "C" fn(usize, usize, *mut usize) -> u32;
type Close = extern "C" fn(*mut usize) -> u32;
type Activity = extern "C" fn(*mut usize, u32);
type Search = extern "C" fn(*const u8, *mut usize, u32) -> *const u8;
type Bind = extern "C" fn(*mut Symbol, u32, *mut usize, *mut usize, *mut u32, *const u8) -> usize;
type Preinit = extern "C" fn(*mut usize);
type Start = extern "C" fn(*mut u64, usize, *const Runtime);
type Flush = extern "C" fn(usize) -> i32;

pub struct Module {
    ns: Box<UnsafeCell<State>>,
    open: Option<Open>,
    close: Option<Close>,
    activity: Option<Activity>,
    search: Option<Search>,
    bind: Option<Bind>,
    preinit: Option<Preinit>,
    flush: Option<Flush>,
}
impl Module {
    pub fn state(&self) -> &State {
        unsafe { &*self.ns.get() }
    }
    fn call<T>(&self, debug: &debug::Debug, stats: &Registry, f: impl FnOnce() -> T) -> T {
        let start = debug.time();
        let slot = (tls::current() + 16) as *mut *mut State;
        // All callbacks are serialized or occur before threads exist. Only
        // this thread switches namespaces. Private graphs have no auditors.
        let old = unsafe { slot.replace(self.ns.get()) };
        let value = f();
        unsafe { slot.write(old) }
        if debug.statistics() {
            stats
                .callback_ns
                .set(stats.callback_ns.get() + debug.time().saturating_sub(start))
        }
        value
    }
}
fn inc(n: &Cell<usize>) {
    n.set(n.get() + 1)
}

macro_rules! hook {
    ($obj:expr,$name:literal,$ty:ty) => {
        function($obj, $name)?.map(|p| unsafe { core::mem::transmute::<usize, $ty>(p) })
    };
}
impl State {
    pub fn capability(&self, name: &str) -> bool {
        self.objects.iter().any(|o| {
            o.tag(14) != 0
                && o.text(o.tag(14)) == Ok("libc.so.1")
                && o.meta
                    .nodes
                    .iter()
                    .any(|n| n.file.is_none() && o.text(n.name as usize) == Ok(name))
        })
    }
    pub fn request(&mut self, list: &str, required: bool) {
        self.audit
            .requests
            .extend(ldso::audit_names(list, self.policy.secure).map(|s| (s.into(), required)));
    }
    pub fn layout(&mut self, skip: usize) -> Result<()> {
        for obj in &mut self.objects {
            self.globals.push(obj.id);
            obj.pins = 1;
            if obj.id == skip {
                continue;
            }
            if let Some(h) = obj.tls() {
                let a = h.align.max(1);
                self.align = self.align.max(a);
                self.static_size = self
                    .static_size
                    .checked_add(h.size)
                    .and_then(|n| n.checked_next_multiple_of(a))
                    .ok_or("TLS overflow")?;
                obj.tls_offset = self.static_size;
            }
        }
        if ENABLED.load(Ordering::Relaxed) && self.static_size > RESERVE {
            return Err("audited startup TLS exceeds 16 MiB".into());
        }
        Ok(())
    }
    fn auditor(&mut self, path: &str, stack: *mut u64, tp: usize) -> Result<()> {
        let mut ns = State::new();
        ns.auditor = true;
        ns.namespace = usize::MAX - self.audit.modules.len();
        ns.static_size = self.static_size;
        ns.align = self.align;
        ns.search = self.search.clone();
        ns.generation = self.generation;
        let root = ns.try_resolve(path, 0)?.ok_or("missing auditor")?;
        if self
            .audit
            .modules
            .iter()
            .any(|a| a.state().objects[0].identity == ns.objects[0].identity)
        {
            return Ok(());
        }
        ns.dependencies(0)?;
        ns.layout(0)?;
        ns.link(0, root, true)?;
        ns.publish_maps();
        let mut start = None;
        let mut flush = None;
        if let Some(lib) = ns
            .objects
            .iter()
            .find(|o| o.tag(14) != 0 && o.text(o.tag(14)) == Ok("libc.so.1"))
        {
            if !ns.capability("SAEOS_RUNTIME_4") {
                return Err("auditor needs ABI 4 libc".into());
            }
            start =
                Some(hook!(lib, "__saeos_dynamic_start", Start).ok_or("missing private startup")?);
            flush = hook!(lib, "fflush", Flush);
        }
        let o = &ns.objects[0];
        let version = hook!(o, "la_version", Version).ok_or("missing la_version")?;
        let module = Module {
            open: hook!(o, "la_objopen", Open),
            close: hook!(o, "la_objclose", Close),
            preinit: hook!(o, "la_preinit", Preinit),
            activity: hook!(o, "la_activity", Activity),
            search: hook!(o, "la_objsearch", Search),
            bind: hook!(o, "la_symbind64", Bind),
            flush,
            ns: Box::new(UnsafeCell::new(ns)),
        };
        // A rejected predecessor might have written its temporary TLS.
        let size = module.state().static_size - self.static_size;
        unsafe {
            ptr::write_bytes((tp - module.state().static_size) as *mut u8, 0, size);
            tls::populate(&module.state().objects, tp)
        }
        let negotiated = module.call(&self.debug, &self.audit, || {
            if let Some(init) = start {
                init(stack, 0, &API4.prefix.base)
            }
            version(2)
        });
        if !ldso::audit_version(negotiated) {
            if let Some(init) = start {
                module.call(&self.debug, &self.audit, || {
                    init(ptr::null_mut(), 0, &API4.prefix.base)
                });
            }
            return Err("unsupported la_version".into());
        }
        let order = module.state().order.clone();
        for id in order {
            let callbacks = module.state().get(id).callbacks(true);
            module.call(&self.debug, &self.audit, || invoke(callbacks));
        }
        self.static_size = module.state().static_size;
        self.align = module.state().align;
        self.generation = module.state().generation;
        self.debug.log(
            debug::AUDIT,
            format_args!(
                "audit: initialized {path} namespace={}",
                module.state().namespace
            ),
        );
        self.audit.modules.push(alloc::rc::Rc::new(module));
        Ok(())
    }
}

pub fn function(o: &Object, name: &str) -> Result<Option<usize>> {
    let Some((_, s)) = o.find(
        &object::Query::new(name, None),
        false,
        &debug::Debug::default(),
    )?
    else {
        return Ok(None);
    };
    let addr = o.base.wrapping_add(s.value);
    if s.info & 15 != 2 || !o.contains(addr, 1, 1) {
        return Err(format!("invalid auditor callback {name}"));
    }
    Ok(Some(addr))
}

pub fn bootstrap(s: &mut State, main: &mut Object, stack: *mut u64) -> Result<usize> {
    if s.audit.requests.is_empty() {
        return Ok(0);
    }
    let start = s.debug.time();
    if let Some(h) = main.tls() {
        s.align = s.align.max(h.align);
        s.static_size = h.size.next_multiple_of(h.align.max(1));
        main.tls_offset = s.static_size;
    }
    if s.static_size > RESERVE {
        return Err("main TLS exceeds audit reserve".into());
    }
    let base = anonymous(RESERVE + tls::RESERVE + ALIGN + 64, 3);
    if base == 0 {
        return Err("cannot reserve audit TLS".into());
    }
    let tp = (base + RESERVE + tls::RESERVE).next_multiple_of(ALIGN);
    unsafe { *(tp as *mut usize) = tp }
    if call(158, 0x1002, tp, 0) != 0 {
        return Err("cannot install audit TLS".into());
    }
    ENABLED.store(true, Ordering::Relaxed);
    let origin = main.path.rsplit_once('/').map_or(".", |p| p.0);
    for (name, required) in core::mem::take(&mut s.audit.requests) {
        let path = name.replace("${ORIGIN}", origin).replace("$ORIGIN", origin);
        if let Err(e) = s.auditor(&path, stack, tp) {
            if required {
                return Err(format!("cannot load auditor {path}: {e}"));
            }
            s.audit.rejected += 1;
            output(
                2,
                &format!("ld-saeos: warning: skipping auditor {path}: {e}\n"),
            );
        }
    }
    s.audit.bootstrap_ns = s.debug.time().saturating_sub(start);
    Ok(tp)
}

impl Registry {
    pub fn open(&self, o: &mut Object, d: &debug::Debug) {
        if self.modules.is_empty() {
            return;
        }
        d.log(debug::AUDIT, format_args!("audit: open {}", o.path));
        o.public.cookies.reserve_exact(self.modules.len());
        for m in &self.modules {
            let map = o.public.map();
            o.public.cookies.push(Cookie {
                word: UnsafeCell::new(map),
                flags: 0,
            });
            let c = o.public.cookies.last_mut().unwrap();
            if let Some(f) = m.open {
                c.flags = m.call(d, self, || f(map, self.lmid, c.word.get()));
                inc(&self.opens);
            }
        }
    }
    pub fn close(&self, o: &Object, d: &debug::Debug) {
        if self.modules.is_empty() {
            return;
        }
        d.log(debug::AUDIT, format_args!("audit: close {}", o.path));
        for (m, c) in self.modules.iter().zip(&o.public.cookies) {
            if let Some(f) = m.close {
                m.call(d, self, || f(c.word.get()));
                inc(&self.closes);
            }
        }
    }
    pub fn activity(&self, root: &Object, phase: i32, d: &debug::Debug) {
        for (m, c) in self.modules.iter().zip(&root.public.cookies) {
            if let Some(f) = m.activity {
                m.call(d, self, || f(c.word.get(), phase as u32))
            }
        }
    }
    pub fn search(
        &self,
        from: &Object,
        path: &str,
        flag: u32,
        d: &debug::Debug,
    ) -> Result<Option<String>> {
        let mut name = path.to_string();
        for (m, c) in self.modules.iter().zip(&from.public.cookies) {
            let Some(f) = m.search else { continue };
            inc(&self.searches);
            let arg = alloc::ffi::CString::new(name.as_bytes()).map_err(|_| "bad audit path")?;
            let result = m.call(d, self, || f(arg.as_ptr().cast(), c.word.get(), flag));
            if result.is_null() {
                return Ok(None);
            }
            let next = string(result)?;
            if name != next {
                d.log(debug::AUDIT, format_args!("audit: search {name} -> {next}"));
                inc(&self.paths);
            }
            name = next;
        }
        Ok(Some(name))
    }
    pub fn shutdown(&self, d: &debug::Debug) {
        for m in self.modules.iter().rev() {
            let order = m.state().order.clone();
            for id in order.into_iter().rev() {
                let callbacks = m.state().get(id).callbacks(false);
                m.call(d, self, || invoke(callbacks))
            }
            if let Some(f) = m.flush {
                m.call(d, self, || f(0));
            }
        }
    }
    pub fn summary(&self, s: &State) {
        if !s.debug.statistics() {
            return;
        }
        let suppressed: usize = self
            .modules
            .iter()
            .map(|m| m.state().audit.suppressed.get())
            .sum();
        s.debug.log(debug::STATISTICS,format_args!("audit-stats: accepted={} rejected={} namespaces={} opens={} closes={} searches={} paths={} binds={} redirects={} suppressed={} bootstrap_ns={} callback_ns={} maps={} inspections={} indexes={}",
        self.modules.len(),self.rejected,self.modules.len(),self.opens.get(),self.closes.get(),self.searches.get(),self.paths.get(),self.bindings.get(),self.redirects.get(),suppressed,self.bootstrap_ns,self.callback_ns.get(),s.adds-s.subs,s.debug.inspections,s.debug.indexes.get()));
    }
}
impl State {
    pub fn audited(
        &self,
        from: usize,
        provider: usize,
        index: usize,
        mut symbol: Symbol,
        lookup: bool,
    ) -> Result<(usize, usize)> {
        let mut value = self.value(provider, symbol);
        let mut alternate = 0;
        if self.audit.modules.is_empty() || symbol.info & 15 != 2 {
            return Ok((value, alternate));
        }
        let source = self.get(from);
        let target = self.get(provider);
        let name = target.text(symbol.name as usize)?;
        let mut flags = if lookup { DLSYM } else { 0 };
        for (i, m) in self.audit.modules.iter().enumerate() {
            let Some(f) = m.bind else { continue };
            let a = &source.public.cookies[i];
            let b = &target.public.cookies[i];
            if a.flags & BIND_FROM == 0 || b.flags & BIND_TO == 0 {
                continue;
            }
            if self.debug.enabled(debug::AUDIT) {
                let v = target.version(index)?.1.unwrap_or("");
                self.debug.log(
                    debug::AUDIT,
                    format_args!(
                        "audit: bind {} -> {} {name}{}{v}",
                        source.path,
                        target.path,
                        if v.is_empty() { "" } else { "@" }
                    ),
                );
            }
            symbol.value = value;
            let mut copy = symbol;
            let next = m.call(&self.debug, &self.audit, || {
                f(
                    &mut copy,
                    index as u32,
                    a.word.get(),
                    b.word.get(),
                    &mut flags,
                    name.as_ptr(),
                )
            });
            inc(&self.audit.bindings);
            if next != value {
                flags |= ALT;
                inc(&self.audit.redirects);
                self.debug.log(
                    debug::AUDIT,
                    format_args!("audit: redirected by {}", m.state().objects[0].path),
                );
                alternate = if let Some(o) = self.objects.iter().find(|o| o.contains(next, 1, 1)) {
                    o.id
                } else if self
                    .audit
                    .modules
                    .iter()
                    .any(|m| m.state().objects.iter().any(|o| o.contains(next, 1, 1)))
                {
                    0 // Private namespaces stay pinned for the process lifetime.
                } else {
                    return Err(format!("invalid audit target for {name}"));
                };
                value = next;
            }
        }
        Ok((value, alternate))
    }
}
pub extern "C" fn preinit() {
    let mut guard = Guard::lock();
    let s = guard.state();
    for (m, c) in s.audit.modules.iter().zip(&s.objects[0].public.cookies) {
        if let Some(f) = m.preinit {
            m.call(&s.debug, &s.audit, || f(c.word.get()))
        }
    }
}
