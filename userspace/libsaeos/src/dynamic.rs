//! Adapter between the C runtime and ld-saeos. The interpreter owns TLS.
use core::{
    ffi::{c_char, c_int, c_void},
    ptr,
    sync::atomic::{AtomicPtr, Ordering},
};
use saeos_elf::Runtime;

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
    main: unsafe extern "C" fn(c_int, *mut *mut c_char, *mut *mut c_char) -> c_int,
    table: *mut Runtime,
) -> ! {
    API.store(table, Ordering::Release);
    if !matches!(
        api().version,
        saeos_elf::RUNTIME_VERSION | saeos_elf::RUNTIME_V2
    ) {
        crate::raw::exit_now(127)
    }
    let info = unsafe { crate::start::init(stack) };
    (api().init)();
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
    if api().version != saeos_elf::RUNTIME_VERSION {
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
        let tp: usize;
        core::arch::asm!("mov {}, fs:[0]",out(reg) tp,options(nostack,readonly));
        (api().release_tls)(tp);
    }
}
