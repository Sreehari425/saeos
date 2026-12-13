//! Adapter between the C runtime and ld-saeos. The interpreter owns TLS.
use core::{
    ffi::{c_char, c_int, c_void},
    ptr,
    sync::atomic::{AtomicPtr, Ordering},
};
use saeos_elf::{
    Runtime,
    link::{IteratorFn, RuntimeV4},
};
pub(crate) static PRIVATE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
// A redirected function can execute outside an audit callback. Restore
// this libc's namespace for its loader requests, including __tls_get_addr.
static CONTEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
struct Namespace(usize);
fn enter() -> Option<Namespace> {
    let ctx = CONTEXT.load(Ordering::Relaxed);
    if ctx == 0 && api().version < 5 {
        return None;
    }
    let old: usize;
    unsafe {
        core::arch::asm!("mov {}, fs:[16]","mov fs:[16], {}",out(reg) old,in(reg) ctx,options(nostack,preserves_flags))
    }
    Some(Namespace(old))
}
impl Drop for Namespace {
    fn drop(&mut self) {
        unsafe {
            core::arch::asm!("mov fs:[16], {}",in(reg) self.0,options(nostack,preserves_flags))
        }
    }
}
fn v4() -> Option<&'static RuntimeV4> {
    if api().version < 4 {
        return None;
    }
    Some(unsafe { &*API.load(Ordering::Acquire).cast::<RuntimeV4>() })
}
fn unsupported() -> i32 {
    let msg = b"introspection requires loader ABI 4\0";
    unsafe {
        ptr::copy_nonoverlapping(msg.as_ptr(), error_buffer(), msg.len());
        PENDING = true;
    }
    -1
}
#[unsafe(no_mangle)]
extern "C" fn dladdr(a: usize, out: *mut usize) -> i32 {
    let _namespace = enter();
    v4().map_or_else(
        || {
            unsupported();
            0
        },
        |t| (t.address)(a, out, ptr::null_mut(), 0),
    )
}
#[unsafe(no_mangle)]
extern "C" fn dladdr1(a: usize, out: *mut usize, extra: *mut usize, flags: i32) -> i32 {
    let _namespace = enter();
    if !matches!(flags, 1 | 2) || extra.is_null() {
        return 0;
    }
    v4().map_or_else(
        || {
            unsupported();
            0
        },
        |t| (t.address)(a, out, extra, flags),
    )
}
#[unsafe(no_mangle)]
extern "C" fn dlinfo(handle: usize, request: i32, out: *mut usize) -> i32 {
    let _namespace = enter();
    let Some(t) = v4() else { return unsupported() };
    let r = (t.info)(handle, request, out, error_buffer());
    if r < 0 {
        unsafe { PENDING = true }
    }
    r
}
#[unsafe(no_mangle)]
extern "C" fn dl_iterate_phdr(callback: Option<IteratorFn>, data: usize) -> i32 {
    let _namespace = enter();
    let (Some(t), Some(f)) = (v4(), callback) else {
        return unsupported();
    };
    (t.iterate)(f, data)
}

static API: AtomicPtr<Runtime> = AtomicPtr::new(ptr::null_mut());
pub fn api() -> &'static Runtime {
    let table = API.load(Ordering::Acquire);
    if table.is_null() {
        crate::raw::exit_now(127)
    }
    unsafe { &*table }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn __saeos_dynamic_start(
    stack: *const u64,
    main: Option<unsafe extern "C" fn(c_int, *mut *mut c_char, *mut *mut c_char) -> c_int>,
    table: *mut Runtime,
) {
    if stack.is_null() && main.is_none() && PRIVATE.load(Ordering::Acquire) {
        if api().version >= 5 {
            crate::c_std::run_exit_handlers();
            if table.is_null() {
                return;
            }
            unsafe {
                crate::c_stdio::fflush(ptr::null_mut());
            }
        }
        unsafe { crate::allocator::release_private() }
        return;
    }
    API.store(table, Ordering::Release);
    if !matches!(
        api().version,
        saeos_elf::RUNTIME_VERSION | 4 | saeos_elf::RUNTIME_V3 | saeos_elf::RUNTIME_V2
    ) {
        crate::raw::exit_now(127)
    }
    // A null entry initializes a private auditor libc without taking exit ownership.
    if main.is_none() {
        let ctx: usize;
        unsafe { core::arch::asm!("mov {}, fs:[16]",out(reg) ctx,options(readonly,nostack)) }
        CONTEXT.store(ctx, Ordering::Release);
        PRIVATE.store(true, Ordering::Release);
    }
    if let Some(v) = v5() {
        let p = (v.services)(if main.is_some() {
            &SERVICES
        } else {
            ptr::null()
        });
        if main.is_none() {
            BASE.store(p.cast_mut(), Ordering::Release);
        }
    }
    let info = unsafe { crate::start::init(stack) };
    let Some(main) = main else {
        // Copy the current C environment into this instance's private heap.
        if let Some(base) = services() {
            let mut cursor = (base.environment)();
            let mut entries = alloc::vec::Vec::new();
            unsafe {
                while !cursor.is_null() && !(*cursor).is_null() {
                    let value = crate::c_std::strdup(*cursor);
                    if value.is_null() {
                        break;
                    }
                    entries.push(value);
                    cursor = cursor.add(1);
                }
                entries.push(ptr::null_mut());
                crate::c::environ = entries.leak().as_mut_ptr();
            }
        }
        return;
    };
    (api().init)();
    if let Some(t) = v4() {
        (t.preinit)()
    }
    let status = unsafe {
        main(
            info.argc as i32,
            info.argv.cast_mut().cast(),
            info.envp.cast_mut().cast(),
        )
    };
    crate::c::exit(status)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn __tls_get_addr(index: *const usize) -> usize {
    let _namespace = enter();
    unsafe { (api().tls)(*index, *index.add(1)) }
}

#[thread_local]
static mut ERROR: [u8; 256] = [0; 256];
#[thread_local]
static mut PENDING: bool = false;

fn error_buffer() -> *mut u8 {
    (&raw mut ERROR).cast()
}

#[unsafe(no_mangle)]
extern "C" fn dlerror() -> *mut u8 {
    unsafe {
        if PENDING {
            PENDING = false;
            error_buffer()
        } else {
            ptr::null_mut()
        }
    }
}
#[unsafe(no_mangle)]
#[unsafe(naked)]
extern "C" fn dlopen(_path: *const u8, _flags: i32) -> usize {
    // The return PC identifies the object whose RUNPATH applies.
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {}", sym open_from);
}
extern "C" fn open_from(path: *const u8, flags: i32, caller: usize) -> usize {
    let _namespace = enter();
    let value = (api().open)(path, flags, caller, error_buffer());
    if value == 0 {
        unsafe { PENDING = true }
    }
    value
}
#[unsafe(no_mangle)]
#[unsafe(naked)]
extern "C" fn dlsym(_handle: usize, _symbol: *const u8) -> usize {
    // RTLD_NEXT is relative to the object containing the call instruction.
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {}", sym symbol_from);
}
extern "C" fn symbol_from(handle: usize, symbol: *const u8, caller: usize) -> usize {
    let _namespace = enter();
    let value = (api().symbol)(handle, symbol, caller, error_buffer());
    if value == 0 {
        unsafe { PENDING = true }
    }
    value
}
#[unsafe(no_mangle)]
#[unsafe(naked)]
extern "C" fn dlvsym(_handle: usize, _symbol: *const u8, _version: *const u8) -> usize {
    core::arch::naked_asm!("mov rcx, [rsp]", "jmp {}",sym versioned_from);
}
extern "C" fn versioned_from(
    handle: usize,
    name: *const u8,
    version: *const u8,
    caller: usize,
) -> usize {
    let _namespace = enter();
    if api().version < saeos_elf::RUNTIME_V3 {
        let msg = b"dlvsym requires loader ABI 3\0";
        unsafe {
            ptr::copy_nonoverlapping(msg.as_ptr(), error_buffer(), msg.len());
            PENDING = true;
        }
        return 0;
    }
    // Only v3 startup supplies a table larger than the original Runtime prefix.
    let table = unsafe { &*API.load(Ordering::Acquire).cast::<saeos_elf::RuntimeV3>() };
    let result = (table.versioned_symbol)(handle, name, version, caller, error_buffer());
    if result == 0 {
        unsafe { PENDING = true }
    }
    result
}
#[unsafe(no_mangle)]
extern "C" fn dlclose(handle: usize) -> i32 {
    let _namespace = enter();
    let status = (api().close)(handle, error_buffer());
    if status != 0 {
        unsafe { PENDING = true }
    }
    status
}

#[unsafe(no_mangle)]
extern "C" fn __saeos_loader_allocations() -> usize {
    (api().live_allocations)()
}

type Destructor = unsafe extern "C" fn(*mut c_void);
#[thread_local]
static mut DESTRUCTORS: alloc::vec::Vec<(Destructor, *mut c_void)> = alloc::vec::Vec::new();

#[unsafe(no_mangle)]
extern "C" fn __cxa_thread_atexit(handler: Destructor, arg: *mut c_void, _dso: *mut c_void) -> i32 {
    if let Some(base) = services() {
        return (base.destructor)(handler, arg, _dso);
    }
    let list = unsafe { &mut *(&raw mut DESTRUCTORS) };
    if list.try_reserve(1).is_err() {
        return -1;
    }
    (api().pin)(handler as usize, true);
    list.push((handler, arg));
    0
}
pub fn cleanup() {
    let list = &raw mut DESTRUCTORS;
    unsafe {
        while let Some((handler, arg)) = (*list).pop() {
            handler(arg);
            (api().pin)(handler as usize, false);
        }
        (*list).shrink_to_fit();
        if ENTRY != 0 {
            let entry = ENTRY;
            ENTRY = 0;
            (api().pin)(entry, false);
        }
        let tp: usize;
        core::arch::asm!("mov {}, fs:[0]",out(reg) tp,options(nostack,readonly));
        (api().release_tls)(tp);
    }
}

use crate::c_pthread as pthread;
use saeos_elf::link::{NamespaceFn, RuntimeV5, ThreadServices};
static SERVICES: ThreadServices = ThreadServices {
    create: pthread::pthread_create,
    join: pthread::pthread_join,
    exit: pthread::pthread_exit,
    key: pthread::pthread_key_create,
    delete: pthread::pthread_key_delete,
    get: pthread::pthread_getspecific,
    set: pthread::pthread_setspecific,
    destructor: __cxa_thread_atexit,
    environment,
    terminate: crate::c::exit,
};
static BASE: AtomicPtr<ThreadServices> = AtomicPtr::new(ptr::null_mut());
pub(crate) fn services() -> Option<&'static ThreadServices> {
    unsafe { BASE.load(Ordering::Acquire).as_ref() }
}
#[thread_local]
pub(crate) static mut ENTRY: usize = 0;

extern "C" fn environment() -> *mut *mut c_char {
    unsafe { crate::c::environ }
}
pub(crate) fn own_exit(pc: usize) {
    if let Some(v) = v5() {
        (v.own_exit)(pc)
    }
}
fn v5() -> Option<&'static RuntimeV5> {
    if api().version < 5 {
        return None;
    }
    Some(unsafe { &*API.load(Ordering::Acquire).cast::<RuntimeV5>() })
}
fn unavailable() -> i32 {
    let msg = b"namespace operations require loader ABI 5\0";
    unsafe {
        ptr::copy_nonoverlapping(msg.as_ptr(), error_buffer(), msg.len());
        PENDING = true;
    }
    -1
}
#[unsafe(no_mangle)]
#[unsafe(naked)]
extern "C" fn dlmopen(_ns: isize, _path: *const u8, _flags: i32) -> usize {
    core::arch::naked_asm!("mov rcx, [rsp]", "jmp {}",sym namespace_from);
}
extern "C" fn namespace_from(ns: isize, path: *const u8, flags: i32, caller: usize) -> usize {
    let _ctx = enter();
    let Some(v) = v5() else {
        unavailable();
        return 0;
    };
    let r = (v.open_ns)(ns, path, flags, caller, error_buffer());
    if r == 0 {
        unsafe { PENDING = true }
    }
    r
}
#[unsafe(no_mangle)]
extern "C" fn dl_iterate_namespaces(cb: Option<NamespaceFn>, data: usize) -> i32 {
    let _ctx = enter();
    let (Some(v), Some(f)) = (v5(), cb) else {
        return unavailable();
    };
    (v.enumerate)(f, data)
}
