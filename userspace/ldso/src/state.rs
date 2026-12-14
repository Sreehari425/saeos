use super::*;
use debug::{BINDINGS, FILES, LIBS, RELOC, SYMBOLS};
use object::{Object, Rela, Symbol};

#[derive(Clone, Copy)]
enum Binding {
    FirstCall,
    Repeated,
    Promotion,
}

#[derive(Default)]
pub struct State {
    pub namespace: usize,
    pub public: bool,
    pub auditor: bool,
    pub global_handle: usize,
    pub global_refs: usize,
    pub exit_owners: Vec<usize>,
    pub retiring: bool,
    pub collecting: bool,
    pub libc_id: usize,
    pub private_start: Option<namespace::Start>,
    pub interpreter: Option<Box<Object>>,
    pub vdso: Option<Box<Object>>,
    pub rendezvous: Box<saeos_elf::link::Rendezvous>,
    pub adds: usize,
    pub subs: usize,
    pub audit: audit::Registry,
    pub objects: Vec<Object>,
    pub search: String,
    pub policy: ldso::Policy,
    pub debug: debug::Debug,
    preloads: Vec<(String, bool)>,
    pub preinitialized: bool,
    pub order: Vec<usize>,
    initialized: Vec<usize>,
    // Promotion order can differ from mapping order.
    pub globals: Vec<usize>,
    local_roots: Vec<usize>,
    scope_epoch: usize,
    pub generation: usize,
    pub static_size: usize,
    pub align: usize,
}
impl State {
    pub fn new() -> Self {
        Self {
            global_handle: 1,
            generation: 1,
            scope_epoch: 1,
            align: 16,
            ..Default::default()
        }
    }
    pub fn get(&self, id: usize) -> &Object {
        self.objects.iter().find(|o| o.id == id).unwrap()
    }
    pub fn get_mut(&mut self, id: usize) -> &mut Object {
        self.objects.iter_mut().find(|o| o.id == id).unwrap()
    }
    pub fn preload(&mut self, list: &str, required: bool) {
        self.preloads.extend(
            ldso::preload_names(list, self.policy.secure).map(|name| (name.into(), required)),
        );
    }
    fn resolve(&mut self, name: &str, parent: usize) -> Result<usize> {
        self.try_resolve(name, parent)?
            .ok_or_else(|| format!("missing library {name}"))
    }
    pub fn try_resolve(&mut self, name: &str, parent: usize) -> Result<Option<usize>> {
        let redirected;
        let mut name = name;
        if parent != 0 && !self.audit.modules.is_empty() {
            let Some(path) = self.audit.search(self.get(parent), name, 1, &self.debug)? else {
                return Ok(None);
            };
            redirected = path;
            name = &redirected;
        }
        if parent != 0 {
            self.debug.log(
                LIBS,
                format_args!("libs: {} needs {name}", self.get(parent).path),
            );
        }
        if !name.contains('/') {
            for obj in &self.objects {
                if obj.tag(14) != 0 && obj.text(obj.tag(14))? == name {
                    self.debug
                        .log(FILES, format_args!("files: reusing {}", obj.path));
                    return Ok(Some(obj.id));
                }
            }
        }
        let mut paths = Vec::new();
        if name.contains('/') {
            if self.policy.secure
                && (name.contains("..")
                    || !(name.starts_with("/lib/") || name.starts_with("/usr/lib/")))
            {
                return Err("untrusted library path".into());
            }
            paths.push((name.to_string(), 0))
        } else {
            if !self.policy.secure {
                let (origin, run) = if parent == 0 {
                    (".", "")
                } else {
                    let obj = self.get(parent);
                    (
                        obj.path.rsplit_once('/').map_or(".", |v| v.0),
                        if obj.tag(29) != 0 {
                            obj.text(obj.tag(29))?
                        } else {
                            ""
                        },
                    )
                };
                for (path, source) in [(&*self.search, 2), (run, 4)] {
                    for dir in path.split(':').filter(|s| !s.is_empty()) {
                        let dir = dir.replace("${ORIGIN}", origin).replace("$ORIGIN", origin);
                        paths.push((format!("{dir}/{name}"), source))
                    }
                }
            }
            paths.push((format!("/lib/{name}"), 64));
            paths.push((format!("/usr/lib/{name}"), 64));
        }
        for (mut path, source) in paths {
            if parent != 0 && source != 0 && !self.audit.modules.is_empty() {
                let Some(next) = self
                    .audit
                    .search(self.get(parent), &path, source, &self.debug)?
                else {
                    continue;
                };
                path = next;
            }
            self.debug.log(LIBS, format_args!("libs: trying {path}"));
            if let Some(obj) = self.objects.iter().find(|o| o.path == path) {
                self.debug
                    .log(FILES, format_args!("files: reusing {}", obj.path));
                return Ok(Some(obj.id));
            }
            let id = namespace::token();
            let Some(mut obj) = Object::library(path, id)? else {
                continue;
            };
            if let Some(existing) = self.objects.iter().find(|o| o.identity == obj.identity) {
                self.debug
                    .log(FILES, format_args!("files: reusing {}", existing.path));
                return Ok(Some(existing.id));
            }
            self.debug
                .log(LIBS, format_args!("libs: selected {}", obj.path));
            self.debug
                .log(FILES, format_args!("files: mapped {} id={id}", obj.path));
            self.generation = id;
            self.audit.open(&mut obj, &self.debug);
            self.objects.push(obj);
            return Ok(Some(id));
        }
        Ok(None)
    }
    pub fn dependencies(&mut self, mut pos: usize) -> Result<()> {
        while pos < self.objects.len() {
            let id = self.objects[pos].id;
            for name in self.objects[pos].needed()? {
                let dep = self.resolve(&name, id)?;
                self.objects[pos].deps.push(dep)
            }
            pos += 1;
        }
        Ok(())
    }
    fn discover(&mut self, main: Object) -> Result<()> {
        self.debug
            .log(FILES, format_args!("files: main {}", main.path));
        let mut main = main;
        self.audit.open(&mut main, &self.debug);
        self.audit.activity(&main, 1, &self.debug);
        if let Some(o) = &mut self.interpreter {
            self.audit.open(o, &self.debug)
        }
        if let Some(o) = &mut self.vdso {
            self.audit.open(o, &self.debug)
        }
        self.objects.push(main);
        // Seed the BFS queue before resolving any DT_NEEDED. Treat preloads
        // as leading main dependencies for the existing postorder init walk.
        for (name, required) in core::mem::take(&mut self.preloads) {
            let origin = self.objects[0].path.rsplit_once('/').map_or(".", |v| v.0);
            let path = name.replace("${ORIGIN}", origin).replace("$ORIGIN", origin);
            match self.try_resolve(&path, 1)? {
                Some(id) => {
                    self.get_mut(id).preload = true;
                    let deps = &mut self.objects[0].deps;
                    if !deps.contains(&id) {
                        deps.push(id);
                    }
                }
                None if required => return Err(format!("missing preload {path}")),
                None => output(
                    2,
                    &format!("ld-saeos: warning: cannot open preload {path}, ignoring\n"),
                ),
            }
        }
        self.dependencies(0)
    }
    fn validate_versions(&mut self, first: usize, list: bool) -> Result<()> {
        let start = self.debug.time();
        if list {
            output(1, "Version requirements:\n");
        }
        for o in &self.objects[first..] {
            for node in &o.meta.nodes {
                let Some(file) = node.file else { continue };
                let file = o.text(file as usize)?;
                let version = o.text(node.name as usize)?;
                // Startup preloads precede the main object's real DT_NEEDED edges.
                let mut deps = o.deps.iter().rev();
                let mut provider = None;
                for tag in o.dynamic_dependencies().rev() {
                    let id = *deps.next().ok_or("missing dependency edge")?;
                    if o.text(tag)? == file {
                        provider = Some(self.get(id));
                        break;
                    }
                }
                let dep = provider.ok_or("version requirement without DT_NEEDED")?;
                self.debug.log(
                    debug::VERSIONS,
                    format_args!("versions: checking {version} in {}", dep.path),
                );
                let found = dep.meta.nodes.iter().any(|v| {
                    v.file.is_none()
                        && v.index > 1
                        && v.hash == node.hash
                        && dep.text(v.name as usize) == Ok(version)
                });
                if list {
                    output(
                        1,
                        &format!(
                            "  {} -> {}: {version} => {}\n",
                            o.path,
                            dep.path,
                            if found { "found" } else { "missing" }
                        ),
                    )
                }
                if !found && !node.weak {
                    return Err(format!(
                        "{}: version '{version}' not found, required by {}",
                        dep.path, o.path
                    ));
                }
            }
        }
        if list {
            output(1, "Version definitions:\n");
            for o in &self.objects {
                for node in &o.meta.nodes {
                    if node.file.is_none() && node.index > 1 {
                        output(
                            1,
                            &format!("  {}: {}\n", o.path, o.text(node.name as usize)?),
                        )
                    }
                }
            }
        }
        self.debug.validation_ns += self.debug.time().saturating_sub(start);
        self.debug.log(
            debug::VERSIONS,
            format_args!("versions: all requirements satisfied"),
        );
        Ok(())
    }
    pub fn inspect(
        &mut self,
        path: String,
        list: bool,
        base: usize,
        vdso: Option<usize>,
    ) -> Result<()> {
        for (name, _) in &self.audit.requests {
            output(1, &format!("audit: {name} inactive during inspection\n"));
        }
        self.discover(Object::inspect(path)?)?;
        if let Some(vdso_base) = vdso.filter(|&v| v != 0) {
            let vdso = Object::vdso(vdso_base)?;
            output(1, &format!("\t{} (0x{:016x})\n", vdso.path, vdso.base));
        }
        for o in &self.objects[1..] {
            let name = if o.tag(14) != 0 {
                o.text(o.tag(14))?
            } else {
                o.path.rsplit('/').next().unwrap()
            };
            output(1, &format!("\t{name} => {} (0x{:016x})\n", o.path, o.base));
        }
        if let Some(interp) = self.objects[0].interpreter_path()
            && !self.objects[1..].iter().any(|o| o.path == interp)
        {
            const LOADER: &str = "/lib/ld-saeos-x86_64.so.1";
            if interp == LOADER {
                output(1, &format!("\t{interp} (0x{base:016x})\n"));
            } else {
                output(1, &format!("\t{interp} => {LOADER} (0x{base:016x})\n"));
            }
        }
        self.validate_versions(0, list)
    }
    pub fn start(&mut self, main: Object) -> Result<()> {
        let skip = if main.tls_offset != 0 { 1 } else { 0 };
        self.discover(main)?;
        self.layout(skip)?;
        self.link(0, 1, false)?;
        self.transition(1);
        self.publish_maps();
        self.audit.activity(&self.objects[0], 0, &self.debug);
        Ok(())
    }
    pub fn open(&mut self, path: String, flags: i32, caller: usize) -> Result<usize> {
        if flags & !259 != 0 || !matches!(flags & 3, 1 | 2) {
            return Err("invalid dlopen flags".into());
        }
        let first = self.objects.len();
        let previous = self.private_start;
        let parent = self
            .caller_id(caller)
            .or_else(|| self.objects.first().map(|o| o.id))
            .unwrap_or(0);
        if first > 0 {
            self.audit.activity(&self.objects[0], 1, &self.debug);
        }
        let root = match self.resolve(&path, parent) {
            Ok(id) => id,
            Err(e) => {
                if first > 0 {
                    self.audit.activity(&self.objects[0], 0, &self.debug);
                }
                return Err(e);
            }
        };
        if first == 0 {
            self.audit.activity(&self.objects[0], 1, &self.debug)
        }
        if let Err(e) = self
            .dependencies(first)
            .and_then(|_| self.link(first, root, flags & 2 != 0))
        {
            for o in self.objects[first..].iter().rev() {
                self.audit.close(o, &self.debug)
            }
            self.audit.activity(&self.objects[0], 0, &self.debug);
            self.private_start = previous;
            if self.public {
                for o in &self.objects[first..] {
                    tls::retire(o)
                }
            }
            self.objects.truncate(first);
            self.scope_epoch += 1;
            return Err(e);
        }
        self.activate(first, previous);
        if flags & 256 != 0 {
            for id in self.scope(root) {
                if !self.globals.contains(&id) {
                    self.globals.push(id);
                }
            }
            self.local_roots.retain(|id| !self.globals.contains(id));
        } else if !self.globals.contains(&root) && !self.local_roots.contains(&root) {
            self.local_roots.push(root);
        }
        self.scope_epoch += 1;
        self.get_mut(root).refs += 1;
        if self.objects.len() != first {
            self.transition(1);
            self.publish_maps();
        }
        self.audit.activity(&self.objects[0], 0, &self.debug);
        Ok(root)
    }
    pub fn scope(&self, root: usize) -> Vec<usize> {
        let mut ids = vec![root];
        let mut index = 0;
        while index < ids.len() {
            for &dep in &self.get(ids[index]).deps {
                if !ids.contains(&dep) {
                    ids.push(dep)
                }
            }
            index += 1;
        }
        ids
    }
    fn caller_id(&self, pc: usize) -> Option<usize> {
        self.objects
            .iter()
            .find(|obj| obj.contains(pc.saturating_sub(1), 1, 1))
            .map(|obj| obj.id)
    }
    fn next_scope(&self, pc: usize) -> Result<Vec<usize>> {
        let caller = self.caller_id(pc).ok_or("unknown RTLD_NEXT caller")?;
        if let Some(scope) = ldso::next_scope(&self.globals, &[], caller) {
            return Ok(scope);
        }
        ldso::next_scope(&self.globals, &self.local_scope(caller), caller)
            .ok_or_else(|| "invalid local scope".into())
    }
    pub fn find(
        &self,
        scope: &[usize],
        name: &str,
        skip: usize,
        version: Option<&str>,
        relocation: bool,
    ) -> Result<Option<(usize, usize, Symbol)>> {
        let q = object::Query::new(name, version);
        self.debug.lookups.set(self.debug.lookups.get() + 1);
        for &id in scope {
            if id == skip {
                continue;
            }
            let obj = self.get(id);
            self.debug
                .log(SYMBOLS, format_args!("symbols: {name} in {}", obj.path));
            if let Some((index, s)) = obj.find(&q, relocation, &self.debug)? {
                if s.info & 15 == 10 {
                    return Err("IFUNC unsupported".into());
                }
                return Ok(Some((id, index, s)));
            }
        }
        self.debug.failed.set(self.debug.failed.get() + 1);
        Ok(None)
    }
    pub fn value(&self, id: usize, s: Symbol) -> usize {
        if s.section == 0xfff1 || s.info & 15 == 6 {
            s.value
        } else {
            self.get(id).base.wrapping_add(s.value)
        }
    }
    pub fn lookup(
        &self,
        handle: usize,
        name: &str,
        caller: usize,
        version: Option<&str>,
    ) -> Result<(usize, usize)> {
        use alloc::borrow::Cow;
        let ids: Cow<'_, [usize]> = if handle == usize::MAX {
            Cow::Owned(self.next_scope(caller)?)
        } else if handle == 0
            && self.public
            && let Some(id) = self.caller_id(caller)
        {
            self.binding_scope(id)
        } else if handle <= 1 || (handle == self.global_handle && self.global_refs > 0) {
            Cow::Borrowed(&self.globals)
        } else if self.objects.iter().any(|o| o.id == handle && o.refs > 0) {
            Cow::Owned(self.scope(handle))
        } else {
            return Err("invalid handle".into());
        };
        let (id, index, s) = match self.find(&ids, name, 0, version, false)? {
            Some(found) => found,
            None => {
                let global = handle <= 1 || (handle == self.global_handle && self.global_refs > 0);
                if global
                    && let Some(vdso) = &self.vdso
                    && let Some((_, s)) =
                        vdso.find(&object::Query::new(name, version), false, &self.debug)?
                {
                    let value = if s.section == 0xfff1 {
                        s.value
                    } else {
                        vdso.base.wrapping_add(s.value)
                    };
                    return Ok((0, value));
                }
                return Err(format!(
                    "undefined symbol {name}{}{}",
                    if version.is_some() { "@" } else { "" },
                    version.unwrap_or("")
                ));
            }
        };
        if self.auditor {
            self.audit.suppressed.set(self.audit.suppressed.get() + 1)
        }
        let value = if self.audit.modules.is_empty() {
            self.value(id, s)
        } else {
            self.audited(
                self.caller_id(caller).unwrap_or(self.objects[0].id),
                id,
                index,
                s,
                true,
            )?
            .0
        };
        Ok((if s.info & 15 == 6 { id } else { 0 }, value))
    }
    fn relocation(&self, id: usize, r: Rela, scope: &[usize]) -> Result<(usize, usize, usize)> {
        let obj = self.get(id);
        let kind = r.info as u32;
        if kind == 0 {
            return Ok((0, 0, 0));
        }
        let target = obj.base.checked_add(r.offset).ok_or("bad relocation")?;
        if kind != 5 && !obj.contains(target, 8, 2) {
            return Err("relocation outside writable data".into());
        }
        let index = r.info >> 32;
        let sym = obj.symbol(index)?;
        let mut alternate = 0;
        let mut owner = id;
        let mut value = 0;
        if index != 0 {
            let name = obj.text(sym.name as usize)?;
            let resolved = if sym.section != 0 && (sym.other & 3 != 0 || sym.info >> 4 == 0) {
                Some((id, index, sym))
            } else {
                self.find(
                    scope,
                    name,
                    if kind == 5 { id } else { 0 },
                    obj.version(index)?.1,
                    true,
                )?
            };
            if let Some((provider, def_index, def)) = resolved {
                owner = provider;
                value = self.value(owner, def);
                if kind == 7 && !self.get(owner).contains(value, 1, 1) {
                    return Err(format!("non-executable PLT target {name} in {}", obj.path));
                }
                if !self.audit.modules.is_empty()
                    && matches!(kind, 1 | 6 | 7)
                    && !(sym.section != 0 && (sym.other & 3 != 0 || sym.info >> 4 == 0))
                {
                    (value, alternate) = self.audited(id, owner, def_index, def, false)?;
                }
                if kind == 5 {
                    if def.size < sym.size
                        || !obj.contains(target, sym.size, 2)
                        || !self.get(owner).contains(value, sym.size, 4)
                    {
                        return Err("invalid COPY".into());
                    }
                    unsafe {
                        ptr::copy_nonoverlapping(value as *const u8, target as *mut u8, sym.size)
                    }
                    return Ok((owner, value, 0));
                }
            } else if sym.info >> 4 != 2 {
                return Err(format!("undefined symbol {name} in {}", obj.path));
            } else if kind == 7 {
                // An undefined weak reference has no provider.
                return Ok((0, 0, 0));
            }
        }
        let result = ldso::relocation(
            kind,
            obj.base,
            value,
            r.addend,
            owner,
            self.get(owner).tls_offset,
        )
        .map_err(|reason| format!("{reason} {kind} in {}", obj.path))?;
        Ok((owner, result, alternate))
    }

    fn trace_binding(&self, id: usize, r: Rela, owner: usize, mode: &str) {
        if r.info >> 32 == 0 || owner == 0 || !self.debug.enabled(BINDINGS) {
            return;
        }
        let obj = self.get(id);
        if let Ok(name) = obj
            .symbol(r.info >> 32)
            .and_then(|s| obj.text(s.name as usize))
        {
            let ver = obj.version(r.info >> 32).ok().and_then(|v| v.1);
            self.debug.log(
                BINDINGS,
                format_args!(
                    "bindings: {} -> {}: {name}{}{} mode={mode}",
                    obj.path,
                    self.get(owner).path,
                    if ver.is_some() { "@" } else { "" },
                    ver.unwrap_or("")
                ),
            );
        }
    }

    // RTLD_NEXT and first calls share the first surviving local load group.
    // A callback pin can outlive the handle that brought in its dependency.
    fn local_scope(&self, id: usize) -> Vec<usize> {
        self.local_roots
            .iter()
            .map(|&root| self.scope(root))
            .find(|group| group.contains(&id))
            .unwrap_or_else(|| self.scope(id))
    }

    fn binding_scope(&self, id: usize) -> alloc::borrow::Cow<'_, [usize]> {
        if self.globals.contains(&id) {
            return alloc::borrow::Cow::Borrowed(&self.globals);
        }
        let mut ids = self.globals.clone();
        ids.extend(
            self.local_scope(id)
                .into_iter()
                .filter(|i| !self.globals.contains(i)),
        );
        alloc::borrow::Cow::Owned(ids)
    }

    fn publish(
        &mut self,
        id: usize,
        index: usize,
        owner: usize,
        value: usize,
        alternate: usize,
        binding: Binding,
    ) {
        let mode = match binding {
            Binding::FirstCall => {
                self.debug.published += 1;
                "lazy"
            }
            Binding::Repeated => {
                self.debug.repeated += 1;
                "repeated"
            }
            Binding::Promotion => {
                self.debug.promoted += 1;
                "promotion"
            }
        };
        let obj = self.get_mut(id);
        if owner != 0 && owner != id && !obj.bindings.contains(&owner) {
            obj.bindings.push(owner)
        }
        if alternate != 0 && alternate != id && !obj.bindings.contains(&alternate) {
            obj.bindings.push(alternate)
        }
        let slot = &mut obj.slots[index];
        let r = slot.rela;
        if !matches!(binding, Binding::Repeated) {
            slot.bound = Some(value);
            // install validated the alignment, mapping and RELRO exclusion.
            // Record the provider edge before making this callable by other CPUs.
            unsafe {
                AtomicUsize::from_ptr((obj.base + r.offset) as *mut usize)
                    .store(value, Ordering::Release)
            }
        }
        self.trace_binding(id, r, owner, mode);
    }

    pub fn resolve_plt(&mut self, id: usize, index: usize) -> Result<usize> {
        let obj = self
            .objects
            .iter()
            .find(|o| o.id == id)
            .ok_or("unknown PLT object")?;
        let slot = *obj.slots.get(index).ok_or("invalid PLT index")?;
        if let Some(addr) = slot.bound {
            return Ok(addr);
        }
        let before = TOTAL.load(Ordering::Relaxed);
        let scope = if self.globals.contains(&id) {
            &self.globals
        } else {
            if obj.scope_epoch != self.scope_epoch {
                let ids = self.binding_scope(id).into_owned();
                let epoch = self.scope_epoch;
                let obj = self.get_mut(id);
                obj.cached_scope = ids;
                obj.scope_epoch = epoch;
                self.debug.scopes += 1;
            } else {
                self.debug.reused += 1;
            }
            &self.get(id).cached_scope
        };
        let (owner, value, alternate) = self.relocation(id, slot.rela, scope)?;
        let mode = if self.policy.no_cache {
            Binding::Repeated
        } else {
            Binding::FirstCall
        };
        self.publish(id, index, owner, value, alternate, mode);
        self.debug.resolver_allocs += TOTAL.load(Ordering::Relaxed) - before;
        Ok(value)
    }

    // Check the entire existing dependency group before changing a single
    // published address. New mappings are still private and can be rolled back.
    pub fn promote(&mut self, root: usize) -> Result<()> {
        let mut changes = Vec::new();
        for id in self.scope(root) {
            let obj = self.get(id);
            if obj.slots.is_empty() {
                continue;
            }
            let scope = self.binding_scope(id);
            for (index, slot) in obj.slots.iter().enumerate() {
                if slot.bound.is_none() {
                    let (owner, value, alternate) = self.relocation(id, slot.rela, &scope)?;
                    changes.push((id, index, owner, value, alternate));
                }
            }
        }
        for (id, index, owner, value, alternate) in changes {
            self.publish(id, index, owner, value, alternate, Binding::Promotion);
        }
        Ok(())
    }

    pub fn link(&mut self, first: usize, root: usize, now: bool) -> Result<()> {
        self.validate_versions(first, false)?;
        let mut scope = self.globals.clone();
        if first != 0 || self.public {
            scope.extend(self.scope(root))
        }
        if self.public {
            self.prepare_private(first, &scope)?;
        }
        let (mut ordinary, mut eager, mut deferred) = (0, 0, 0);
        for i in (first..self.objects.len()).rev() {
            let obj = &self.objects[i];
            if obj.tag(8) != 0 && (obj.tag(9) != 24 || obj.tag(7) == 0)
                || obj.tag(2) != 0 && (obj.tag(20) != 7 || obj.tag(23) == 0)
            {
                return Err("expected RELA".into());
            }
            let mut bindings = Vec::new();
            let lazy = self.policy.lazy(obj.bind_now(), now);
            self.debug.log(
                RELOC,
                format_args!(
                    "reloc: {} mode={}",
                    obj.path,
                    if lazy { "lazy" } else { "eager" }
                ),
            );
            let mut slots = Vec::new();
            for (tag, len) in [(7, 8), (23, 2)] {
                let entries = obj.table::<Rela>(obj.tag(tag), obj.tag(len))?.to_vec();
                if tag == 23 && lazy && !entries.is_empty() {
                    slots = plt::install(obj, &entries)?;
                    deferred += entries.len();
                    continue;
                }
                for r in entries {
                    let kind = r.info as u32;
                    if kind == 0 {
                        continue;
                    }
                    if tag == 23 && kind != 7 {
                        return Err("unsupported PLT relocation".into());
                    }
                    let (owner, value, alternate) = self.relocation(obj.id, r, &scope)?;
                    if kind != 5 {
                        unsafe { ptr::write_unaligned((obj.base + r.offset) as *mut usize, value) }
                    }
                    if tag == 23 {
                        eager += 1;
                    } else {
                        ordinary += 1;
                    }
                    if alternate != 0 && alternate != obj.id && !bindings.contains(&alternate) {
                        bindings.push(alternate)
                    }
                    self.trace_binding(obj.id, r, owner, "eager");
                    if owner != 0 && owner != obj.id && !bindings.contains(&owner) {
                        bindings.push(owner)
                    }
                }
            }
            for address in obj
                .callbacks(true)
                .into_iter()
                .chain(obj.callbacks(false))
                .chain(obj.array(32, 33))
            {
                if address != 0
                    && address != usize::MAX
                    && !self
                        .objects
                        .iter()
                        .any(|provider| provider.contains(address, 1, 1))
                {
                    return Err(format!("invalid initializer or finalizer in {}", obj.path));
                }
            }
            obj.seal()?;
            self.objects[i].bindings = bindings;
            self.objects[i].slots = slots;
        }
        if now {
            self.promote(root)?;
        }
        self.debug.loaded += self.objects.len() - first;
        self.debug.ordinary += ordinary;
        self.debug.eager += eager;
        self.debug.deferred += deferred;
        self.order = ldso::init_order(root, |id| {
            let object = self.get(id);
            (!object.initialized).then_some(object.deps.as_slice())
        });
        Ok(())
    }

    pub fn begin_initializer(&mut self, id: usize) -> Option<Vec<usize>> {
        if self.get(id).initialized {
            return None;
        }
        self.initialized.push(id);
        let obj = self.get_mut(id);
        obj.initialized = true;
        obj.pins += 1;
        Some(obj.callbacks(true))
    }
    // Mark from startup objects, explicit handles and pinned callbacks.
    // A cycle with no incoming live edge can therefore be unloaded as a unit.
    fn live(&self) -> Vec<usize> {
        let mut live: Vec<_> = self
            .objects
            .iter()
            .filter(|o| {
                o.refs > 0 || o.pins > 0 || self.exit_owners.contains(&o.id) || self.global_refs > 0
            })
            .map(|o| o.id)
            .collect();
        let mut pos = 0;
        while pos < live.len() {
            let o = self.get(live[pos]);
            for &dep in o.deps.iter().chain(&o.bindings) {
                if !live.contains(&dep) {
                    live.push(dep)
                }
            }
            pos += 1;
        }
        live
    }
    pub fn next_finalizer(&mut self, all: bool) -> Option<(usize, Vec<usize>)> {
        let live = self.live();
        let pos = self
            .initialized
            .iter()
            .rposition(|id| all || !live.contains(id))?;
        let id = self.initialized.remove(pos);
        let obj = self.get_mut(id);
        obj.pins += 1;
        obj.initialized = false;
        Some((id, obj.callbacks(false)))
    }
    pub fn sweep(&mut self) {
        self.scope_epoch += 1;
        let live = self.live();
        let changed = live.len() != self.objects.len();
        if changed {
            self.audit.activity(&self.objects[0], 2, &self.debug);
            for o in self.objects.iter().rev().filter(|o| !live.contains(&o.id)) {
                self.audit.close(o, &self.debug)
            }
            self.transition(2);
        }
        if self.public {
            for o in self.objects.iter().filter(|o| !live.contains(&o.id)) {
                tls::retire(o);
            }
        }
        self.objects.retain(|o| {
            if live.contains(&o.id) {
                return true;
            }
            self.debug.unloaded += 1;
            self.debug
                .log(FILES, format_args!("files: unloading {}", o.path));
            false
        });
        self.order.retain(|id| live.contains(id));
        self.globals.retain(|id| live.contains(id));
        self.local_roots.retain(|id| live.contains(id));
        if changed {
            self.publish_maps();
            if let Some(root) = self.objects.first() {
                self.audit.activity(root, 0, &self.debug);
            }
        }
        tls::changed();
    }
}
