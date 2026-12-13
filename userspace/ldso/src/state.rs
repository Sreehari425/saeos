use super::*;
use object::{Object, Rela, Symbol};
#[derive(Default)]
pub struct State {
    pub objects: Vec<Object>,
    pub search: String,
    pub secure: bool,
    preloads: Vec<(String, bool)>,
    pub preinitialized: bool,
    pub order: Vec<usize>,
    initialized: Vec<usize>,
    // Promotion order can differ from mapping order.
    globals: Vec<usize>,
    local_roots: Vec<usize>,
    pub generation: usize,
    pub static_size: usize,
    pub align: usize,
}
impl State {
    pub fn new() -> Self {
        Self {
            generation: 1,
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
        self.preloads
            .extend(ldso::preload_names(list, self.secure).map(|name| (name.into(), required)));
    }
    fn resolve(&mut self, name: &str, parent: usize) -> Result<usize> {
        self.try_resolve(name, parent)?
            .ok_or_else(|| format!("missing library {name}"))
    }
    fn try_resolve(&mut self, name: &str, parent: usize) -> Result<Option<usize>> {
        if !name.contains('/') {
            for obj in &self.objects {
                if obj.tag(14) != 0 && obj.text(obj.tag(14))? == name {
                    return Ok(Some(obj.id));
                }
            }
        }
        let mut paths = Vec::new();
        if name.contains('/') {
            if self.secure
                && (name.contains("..")
                    || !(name.starts_with("/lib/") || name.starts_with("/usr/lib/")))
            {
                return Err("untrusted library path".into());
            }
            paths.push(name.to_string())
        } else {
            if !self.secure {
                let obj = self.get(parent);
                let origin = obj.path.rsplit_once('/').map_or(".", |v| v.0);
                let run = if obj.tag(29) != 0 {
                    obj.text(obj.tag(29))?
                } else {
                    ""
                };
                for dir in self
                    .search
                    .split(':')
                    .chain(run.split(':'))
                    .filter(|s| !s.is_empty())
                {
                    let dir = dir.replace("${ORIGIN}", origin).replace("$ORIGIN", origin);
                    paths.push(format!("{dir}/{name}"))
                }
            }
            paths.push(format!("/lib/{name}"));
            paths.push(format!("/usr/lib/{name}"));
        }
        for path in paths {
            if let Some(obj) = self.objects.iter().find(|o| o.path == path) {
                return Ok(Some(obj.id));
            }
            let id = self.generation + 1;
            let Some(obj) = Object::library(path, id)? else {
                continue;
            };
            if let Some(existing) = self.objects.iter().find(|o| o.identity == obj.identity) {
                return Ok(Some(existing.id));
            }
            self.generation = id;
            self.objects.push(obj);
            return Ok(Some(id));
        }
        Ok(None)
    }
    fn dependencies(&mut self, mut pos: usize) -> Result<()> {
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
        self.objects.push(main);
        // Seed the BFS queue before resolving any DT_NEEDED. Treat preloads
        // as leading main dependencies for the existing postorder init walk.
        for (name, required) in core::mem::take(&mut self.preloads) {
            let origin = self.objects[0].path.rsplit_once('/').map_or(".", |v| v.0);
            let path = name.replace("${ORIGIN}", origin).replace("$ORIGIN", origin);
            match self.try_resolve(&path, 1)? {
                Some(id) => {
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
    pub fn inspect(&mut self, path: String) -> Result<()> {
        self.discover(Object::inspect(path)?)?;
        for o in &self.objects[1..] {
            let name = if o.tag(14) != 0 {
                o.text(o.tag(14))?
            } else {
                o.path.rsplit('/').next().unwrap()
            };
            output(1, &format!("{name} => {}\n", o.path))
        }
        Ok(())
    }
    pub fn start(&mut self, main: Object) -> Result<()> {
        self.discover(main)?;
        for obj in &mut self.objects {
            self.globals.push(obj.id);
            obj.pins = 1;
            if let Some(h) = obj.tls() {
                let align = h.align.max(1);
                self.align = self.align.max(align);
                self.static_size = (self.static_size + h.size).next_multiple_of(align);
                obj.tls_offset = self.static_size;
            }
        }
        self.link(0, 1)
    }
    pub fn open(&mut self, path: String, flags: i32, caller: usize) -> Result<usize> {
        if flags & !259 != 0 || !matches!(flags & 3, 1 | 2) {
            return Err("invalid dlopen flags".into());
        }
        let first = self.objects.len();
        let parent = self.caller_id(caller).unwrap_or(1);
        let root = self.resolve(&path, parent)?;
        if let Err(e) = self
            .dependencies(first)
            .and_then(|_| self.link(first, root))
        {
            self.objects.truncate(first);
            return Err(e);
        }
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
        self.get_mut(root).refs += 1;
        Ok(root)
    }
    fn scope(&self, root: usize) -> Vec<usize> {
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
        // Prefer the first surviving group that loaded this object. Derive
        // membership from live edges so closing a group cannot leave stale IDs.
        for &root in &self.local_roots {
            if let Some(scope) = ldso::next_scope(&self.globals, &self.scope(root), caller) {
                return Ok(scope);
            }
        }
        // A callback pin can outlive the handle that loaded its dependency.
        ldso::next_scope(&self.globals, &self.scope(caller), caller)
            .ok_or_else(|| "invalid local scope".into())
    }
    fn find(&self, scope: &[usize], name: &str, skip: usize) -> Result<Option<(usize, Symbol)>> {
        for &id in scope {
            if id != skip
                && let Some(s) = self.get(id).find(name)?
            {
                if s.info & 15 == 10 {
                    return Err("IFUNC unsupported".into());
                }
                return Ok(Some((id, s)));
            }
        }
        Ok(None)
    }
    fn value(&self, id: usize, s: Symbol) -> usize {
        if s.section == 0xfff1 || s.info & 15 == 6 {
            s.value
        } else {
            self.get(id).base.wrapping_add(s.value)
        }
    }
    pub fn lookup(&self, handle: usize, name: &str, caller: usize) -> Result<(usize, usize)> {
        let ids = if handle == usize::MAX {
            self.next_scope(caller)?
        } else if handle <= 1 {
            self.globals.clone()
        } else if self.objects.iter().any(|o| o.id == handle && o.refs > 0) {
            self.scope(handle)
        } else {
            return Err("invalid handle".into());
        };
        let (id, s) = self
            .find(&ids, name, 0)?
            .ok_or_else(|| format!("undefined symbol {name}"))?;
        Ok((if s.info & 15 == 6 { id } else { 0 }, self.value(id, s)))
    }
    fn relocate(&self, id: usize, r: Rela, scope: &[usize]) -> Result<usize> {
        let obj = self.get(id);
        let kind = r.info as u32;
        if kind == 0 {
            return Ok(0);
        }
        let target = obj.base.checked_add(r.offset).ok_or("bad relocation")?;
        if !obj.contains(target, 8, 2) {
            return Err("relocation outside writable data".into());
        }
        let index = r.info >> 32;
        let sym = obj.symbol(index)?;
        let mut owner = id;
        let mut value = 0;
        if index != 0 {
            let name = obj.text(sym.name as usize)?;
            let resolved = if sym.section != 0 && (sym.other & 3 != 0 || sym.info >> 4 == 0) {
                Some((id, sym))
            } else {
                self.find(scope, name, if kind == 5 { id } else { 0 })?
            };
            if let Some((provider, def)) = resolved {
                owner = provider;
                value = self.value(owner, def);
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
                    return Ok(owner);
                }
            } else if sym.info >> 4 != 2 {
                return Err(format!("undefined symbol {name} in {}", obj.path));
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
        unsafe { ptr::write_unaligned(target as *mut usize, result) }
        Ok(owner)
    }
    fn link(&mut self, first: usize, root: usize) -> Result<()> {
        let mut scope = self.globals.clone();
        if first != 0 {
            scope.extend(self.scope(root))
        }
        for i in (first..self.objects.len()).rev() {
            let obj = &self.objects[i];
            if obj.tag(8) != 0 && obj.tag(9) != 24 || obj.tag(2) != 0 && obj.tag(20) != 7 {
                return Err("expected RELA".into());
            }
            let mut bindings = Vec::new();
            for (tag, len) in [(7, 8), (23, 2)] {
                let entries = obj.table::<Rela>(obj.tag(tag), obj.tag(len))?.to_vec();
                for r in entries {
                    let owner = self.relocate(obj.id, r, &scope)?;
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
        }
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
            .filter(|o| o.refs > 0 || o.pins > 0)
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
        let live = self.live();
        self.objects.retain(|o| live.contains(&o.id));
        self.order.retain(|id| live.contains(id));
        self.globals.retain(|id| live.contains(id));
        self.local_roots.retain(|id| live.contains(id));
        self.generation += 1;
    }
}
