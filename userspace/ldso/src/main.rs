#![no_std]
#![feature(once_cell_try)]
#![no_main]

extern crate alloc;
use alloc::{
    boxed::Box,
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::{
    alloc::{GlobalAlloc, Layout},
    arch::{asm, global_asm},
    ffi::CStr,
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};
use saeos_elf::Runtime;
mod arena;
mod audit;
mod command;
mod debug;
mod inspect;
mod namespace;
mod object;
mod plt;
#[allow(dead_code)]
#[path = "../../libsaeos/src/startinfo.rs"]
mod startinfo;
mod state;
mod tls;
use state::State;
type Result<T> = core::result::Result<T, String>;

// ld.lld resolves these RIP-relative references locally. The SDK audit
// guarantees a single RELA table containing only R_X86_64_RELATIVE.
global_asm!(
    r#"
.hidden __ehdr_start
.hidden _DYNAMIC
.global _start
_start:
 lea rbx,[rip+__ehdr_start]
 lea rsi,[rip+_DYNAMIC]
 xor eax,eax
 xor ecx,ecx
1:
 mov rdi,[rsi]
 test rdi,rdi
 jz 2f
 cmp rdi,7
 cmove rax,[rsi+8]
 cmp rdi,8
 cmove rcx,[rsi+8]
 add rsi,16
 jmp 1b
2:
 add rax,rbx
3:
 test rcx,rcx
 jz 4f
 cmp qword ptr [rax+8],8
 jne 5f
 mov rdi,[rax]
 mov rsi,[rax+16]
 add rsi,rbx
 mov [rbx+rdi],rsi
 add rax,24
 sub rcx,24
 jmp 3b
4:
 mov rdi,rsp
 mov rsi,rbx
 call boot
 mov rdx,[rip+SELECTED_API]
 xor ebp,ebp
 jmp rax
5:
 ud2
"#
);

fn syscall(n: usize, args: [usize; 6]) -> isize {
    let result: isize;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") n => result,
            in("rdi") args[0], in("rsi") args[1], in("rdx") args[2],
            in("r10") args[3], in("r8") args[4], in("r9") args[5],
            out("rcx") _, out("r11") _, options(nostack)
        )
    }
    result
}
fn call(n: usize, a: usize, b: usize, c: usize) -> isize {
    syscall(n, [a, b, c, 0, 0, 0])
}
fn output(fd: usize, s: &str) {
    call(1, fd, s.as_ptr() as usize, s.len());
}
fn exit(code: usize) -> ! {
    call(231, code, 0, 0);
    unsafe { asm!("ud2", options(noreturn)) }
}
fn fatal(s: &str) -> ! {
    output(2, "ld-saeos: ");
    output(2, s);
    output(2, "\n");
    exit(127)
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    fatal("internal loader error")
}
fn anonymous(size: usize, prot: usize) -> usize {
    let p = syscall(9, [0, size, prot, 0x22, usize::MAX, 0]);
    if p <= 0 { 0 } else { p as usize }
}
static TOTAL: AtomicUsize = AtomicUsize::new(0);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
extern "C" fn live_allocations() -> usize {
    ALLOCATIONS.load(Ordering::Relaxed)
}

struct Heap;
#[global_allocator]
static HEAP: Heap = Heap;
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if l.align() > 4096 {
            return ptr::null_mut();
        }
        let address = arena::claim(l).map_or_else(|| anonymous(l.size(), 3), |p| p as usize);
        if address != 0 {
            TOTAL.fetch_add(1, Ordering::Relaxed);
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        address as *mut u8
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if !arena::release(p, l) {
            call(11, p as usize, l.size(), 0);
        }
        ALLOCATIONS.fetch_sub(1, Ordering::Relaxed);
    }
}

fn string(p: *const u8) -> Result<String> {
    if p.is_null() {
        return Err("null string".into());
    }
    unsafe { CStr::from_ptr(p.cast()) }
        .to_str()
        .map(String::from)
        .map_err(|_| "invalid path or symbol".into())
}

// The lock is recursive for constructors. Borrow State only between calls
// into user code, so nested loads can change the object list.
static OWNER: AtomicUsize = AtomicUsize::new(0);
static mut STATE: *mut State = ptr::null_mut();
struct Guard(bool);
impl Guard {
    fn lock() -> Self {
        let tid = call(186, 0, 0, 0) as usize;
        loop {
            match OWNER.compare_exchange(0, tid, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => return Self(true),
                Err(owner) if owner == tid => return Self(false),
                _ => {
                    call(24, 0, 0, 0);
                }
            }
        }
    }
    fn state(&mut self) -> &mut State {
        unsafe { &mut *audit::active(STATE) }
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        if self.0 {
            OWNER.store(0, Ordering::Release)
        }
    }
}
fn report<T: Default>(result: Result<T>, buf: *mut u8) -> T {
    match result {
        Ok(v) => v,
        Err(message) => {
            let len = message.len().min(255);
            unsafe {
                ptr::copy_nonoverlapping(message.as_ptr(), buf, len);
                *buf.add(len) = 0
            }
            T::default()
        }
    }
}
extern "C" fn open(name: *const u8, flags: i32, caller: usize, error: *mut u8) -> usize {
    let mut g = Guard::lock();
    let id = g.state().namespace as isize;
    namespace::open(id, name, flags, caller, error)
}
extern "C" fn symbol(handle: usize, name: *const u8, caller: usize, error: *mut u8) -> usize {
    lookup(handle, name, None, caller, error)
}
extern "C" fn versioned_symbol(
    handle: usize,
    name: *const u8,
    version: *const u8,
    caller: usize,
    error: *mut u8,
) -> usize {
    lookup(handle, name, Some(version), caller, error)
}
fn lookup(
    handle: usize,
    name: *const u8,
    version: Option<*const u8>,
    caller: usize,
    error: *mut u8,
) -> usize {
    let mut guard = Guard::lock();
    let _target = namespace::handle(&mut guard, handle);
    let result = string(name).and_then(|s| {
        let v = version.map(string).transpose()?;
        guard.state().lookup(handle, &s, caller, v.as_deref())
    });
    match result {
        Ok((id, offset)) if id != 0 => tls::address(id, offset),
        other => report(other.map(|(_, v)| v), error),
    }
}
extern "C" fn close(handle: usize, error: *mut u8) -> i32 {
    let mut guard = Guard::lock();
    if guard.state().auditor {
        report::<()>(Err("dlclose from auditor unsupported".into()), error);
        return -1;
    }
    let _target = namespace::handle(&mut guard, handle);
    if handle == guard.state().global_handle && handle != 1 {
        if guard.state().global_refs == 0 {
            report::<()>(Err("invalid scope handle".into()), error);
            return -1;
        }
        guard.state().global_refs -= 1;
        collect(false);
        return 0;
    }
    if handle == 1 {
        return 0;
    }
    let Some(obj) = guard
        .state()
        .objects
        .iter_mut()
        .find(|o| o.id == handle && o.refs > 0)
    else {
        report::<()>(Err("invalid handle".into()), error);
        return -1;
    };
    obj.refs -= 1;
    collect(false);
    0
}
extern "C" fn pin(address: usize, add: bool) {
    let mut guard = Guard::lock();
    let _target = namespace::address(&mut guard, address);
    if let Some(obj) = guard
        .state()
        .objects
        .iter_mut()
        .find(|o| o.contains(address, 1, 1))
    {
        if add {
            obj.pins += 1
        } else {
            obj.pins = obj.pins.saturating_sub(1)
        }
    }
    if !add {
        collect(false)
    }
}
fn invoke(functions: Vec<usize>) {
    for f in functions {
        if f != 0 && f != usize::MAX {
            unsafe { core::mem::transmute::<usize, extern "C" fn()>(f)() }
        }
    }
}
extern "C" fn initialize() {
    let mut guard = Guard::lock();
    // A constructor can dlopen another graph. Give that nested call its own
    // pending list so it cannot start the outer graph's dependants early.
    let pending = core::mem::take(&mut guard.state().order);
    if !guard.state().preinitialized {
        guard.state().preinitialized = true;
        invoke(guard.state().objects[0].array(32, 33));
    }
    for id in pending {
        let Some(functions) = guard.state().begin_initializer(id) else {
            continue;
        };
        invoke(functions);
        guard.state().get_mut(id).pins -= 1;
    }
}
fn collect(all: bool) {
    let mut guard = Guard::lock();
    if guard.state().public {
        namespace::collect(&mut guard, all);
        return;
    }
    while let Some((id, functions)) = guard.state().next_finalizer(all) {
        invoke(functions);
        guard.state().get_mut(id).pins -= 1;
    }
    if !all {
        guard.state().sweep()
    }
}
extern "C" fn finish() {
    namespace::finish();
    collect(true);
    let mut guard = Guard::lock();
    let state = guard.state();
    if !state.audit.modules.is_empty() {
        state.audit.activity(&state.objects[0], 2, &state.debug);
        for o in state.images().collect::<Vec<_>>().into_iter().rev() {
            state.audit.close(o, &state.debug)
        }
        state.audit.activity(&state.objects[0], 0, &state.debug);
        state.audit.shutdown(&state.debug);
    }
    state.audit.summary(state);
    state.debug.summary("final", &state.objects);
}
#[unsafe(no_mangle)]
static mut SELECTED_API: *const Runtime = ptr::null();
const fn runtime(version: usize) -> Runtime {
    Runtime {
        version,
        init: initialize,
        fini: finish,
        alloc_tls: tls::allocate,
        release_tls: tls::release,
        tls: tls::address,
        open,
        symbol,
        close,
        pin,
        live_allocations,
    }
}
static API2: Runtime = runtime(saeos_elf::RUNTIME_V2);
static API3: saeos_elf::RuntimeV3 = saeos_elf::RuntimeV3 {
    base: runtime(saeos_elf::RUNTIME_V3),
    versioned_symbol,
};

const API4: saeos_elf::link::RuntimeV4 = saeos_elf::link::RuntimeV4 {
    prefix: saeos_elf::RuntimeV3 {
        base: runtime(4),
        versioned_symbol,
    },
    address: inspect::address,
    info: inspect::info,
    iterate: inspect::iterate,
    preinit: audit::preinit,
};
static API5: saeos_elf::link::RuntimeV5 = saeos_elf::link::RuntimeV5 {
    prefix: saeos_elf::link::RuntimeV4 {
        prefix: saeos_elf::RuntimeV3 {
            base: runtime(5),
            versioned_symbol,
        },
        ..API4
    },
    open_ns: namespace::open,
    enumerate: namespace::enumerate,
    own_exit: namespace::own_exit,
    services: namespace::services,
};
#[unsafe(no_mangle)]
extern "C" fn boot(stack: *mut u64, base: usize) -> usize {
    let info = unsafe { startinfo::StartInfo::from_stack(stack) };
    let mut state = State::new();
    let mut env = info.envp;
    state.policy.secure = info.aux(23) == Some(1);
    while !state.policy.secure && unsafe { !(*env).is_null() } {
        if let Ok(s) = string(unsafe { *env }) {
            if let Some(list) = s.strip_prefix("LD_AUDIT=") {
                state.request(list, false)
            } else if let Some(path) = s.strip_prefix("LD_LIBRARY_PATH=") {
                state.search = path.into()
            } else if let Some(list) = s.strip_prefix("LD_PRELOAD=") {
                state.preload(list, false);
            } else if let Some(list) = s.strip_prefix("LD_DEBUG=") {
                state.debug.configure(list);
            } else if let Some(v) = s.strip_prefix("LD_BIND_NOW=") {
                state.policy.now = !v.is_empty();
            } else if let Some(v) = s.strip_prefix("LD_BIND_NOT=") {
                state.policy.no_cache = !v.is_empty();
            }
        }
        env = unsafe { env.add(1) };
    }
    let start = state.debug.time();
    object::seal_self(base).unwrap_or_else(|e| fatal(&e));
    let (mut main, entry) = if info.aux(7).unwrap_or(0) == 0 {
        command::run(&mut state, stack, info, base).unwrap_or_else(|e| fatal(&e))
    } else {
        (
            object::Object::main(&info).unwrap_or_else(|e| fatal(&e)),
            info.aux(9).unwrap() as usize,
        )
    };
    state
        .prepare_debug(&main, base, info.aux(33).map(|v| v as usize))
        .unwrap_or_else(|e| fatal(&e));
    let early = audit::bootstrap(&mut state, &mut main, stack).unwrap_or_else(|e| fatal(&e));
    state.start(main).unwrap_or_else(|e| fatal(&e));
    let api = if state.capability("SAEOS_RUNTIME_5") {
        &API5.prefix.prefix.base
    } else if state.capability("SAEOS_RUNTIME_4") {
        &API4.prefix.base
    } else if state.capability("SAEOS_RUNTIME_3") {
        &API3.base
    } else {
        &API2
    };
    unsafe {
        namespace::STACK = stack;
        SELECTED_API = api;
        STATE = Box::into_raw(Box::new(state))
    }
    if early == 0 {
        let tp = tls::allocate(ptr::null_mut());
        if tp == 0 || call(158, 0x1002, tp, 0) != 0 {
            fatal("cannot install TLS")
        }
    } else {
        unsafe {
            tls::populate(&(*STATE).objects, early);
            tls::register(early)
        }
    }
    let state = unsafe { &mut *STATE };
    state.debug.startup_ns = state.debug.time().saturating_sub(start);
    state.debug.summary("startup", &state.objects);
    entry
}
