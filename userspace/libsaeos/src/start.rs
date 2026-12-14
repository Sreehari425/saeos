//! Program entry and the panic handler.
//!
//! ```text
//! kernel exec -> _start (rsp = argc, argv..., NULL, envp..., NULL, auxv...)
//!   -> start: save argv/envp, set up thread-local storage
//!   -> saeos_main(Args) (the program's `main`, via `entry!`)
//!   -> exit(code): flush stdout, end the process
//! ```

use crate::startinfo::StartInfo;

/// The program's arguments, from the initial stack (see also
/// [`crate::env::args`]).
#[derive(Clone, Copy)]
pub struct Args {
    count: usize,
    vector: *const *const u8,
}

impl Args {
    pub fn count(&self) -> usize {
        self.count
    }

    /// Argument `index` without its NUL.
    pub fn get(&self, index: usize) -> Option<&'static [u8]> {
        if index >= self.count {
            return None;
        }
        Some(unsafe { crate::startinfo::c_string(crate::startinfo::entry(self.vector, index)) })
    }
}

#[cfg(not(feature = "c-sdk"))]
unsafe extern "Rust" {
    /// Defined by [`crate::entry!`].
    fn saeos_main(args: Args) -> i32;
}

/// Declare the program's `main(Args) -> i32`.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        fn saeos_main(args: $crate::Args) -> i32 {
            $main(args)
        }
    };
}

/// The ELF entry point. The kernel starts us with rsp at argc and nothing
/// else set up; align the stack as the SysV ABI requires for a call.
///
/// # Safety
/// Only the kernel may enter here, with the initial stack `exec` builds.
#[unsafe(naked)]
#[unsafe(no_mangle)]
#[cfg(not(feature = "c-sdk"))]
pub unsafe extern "C" fn _start() -> ! {
    core::arch::naked_asm!(
        "mov rdi, rsp",
        "and rsp, -16",
        "xor ebp, ebp",
        "call {start}",
        "ud2",
        start = sym start,
    )
}

pub(crate) unsafe fn init(stack: *const u64) -> StartInfo {
    let info = unsafe { StartInfo::from_stack(stack) };
    // Thread-local storage first: errno lives there.
    #[cfg(not(feature = "shared-libc"))]
    crate::tls::init(&info);
    crate::env::init(info);
    crate::vdso::init(&info);
    #[cfg(feature = "c-runtime")]
    unsafe {
        crate::c::environ = info.envp.cast_mut().cast();
    }
    info
}

#[cfg(not(feature = "c-sdk"))]
unsafe extern "C" fn start(stack: *const u64) -> ! {
    let info = unsafe { init(stack) };
    let args = Args {
        count: info.argc,
        vector: info.argv,
    };
    crate::process::exit(unsafe { saeos_main(args) })
}

#[cfg(all(feature = "c-sdk", not(feature = "shared-libc")))]
type InitFn = unsafe extern "C" fn();

#[cfg(all(feature = "c-sdk", not(feature = "shared-libc")))]
unsafe fn run_initializers() {
    unsafe extern "C" {
        static __preinit_array_start: InitFn;
        static __preinit_array_end: InitFn;
        static __init_array_start: InitFn;
        static __init_array_end: InitFn;
        static __fini_array_start: InitFn;
        static __fini_array_end: InitFn;
    }

    // Linker symbols can have exactly the same address (empty arrays).
    // Hide their values from Rust's distinct-static pointer assumptions.
    macro_rules! address {
        ($symbol:ident) => {{
            let address: usize;
            unsafe {
                core::arch::asm!(
                    "lea {address}, [rip + {symbol}]",
                    address = out(reg) address,
                    symbol = sym $symbol,
                    options(pure, nomem, nostack, preserves_flags),
                );
            }
            address
        }};
    }

    let step = size_of::<InitFn>();
    extern "C" fn finalize() {
        let start = address!(__fini_array_start);
        let mut next = address!(__fini_array_end);
        while next > start {
            next -= size_of::<InitFn>();
            unsafe { core::ptr::with_exposed_provenance::<InitFn>(next).read()() };
        }
    }

    if crate::c_std::atexit(finalize) != 0 {
        crate::c_std::abort();
    }
    for (mut next, end) in [
        (
            address!(__preinit_array_start),
            address!(__preinit_array_end),
        ),
        (address!(__init_array_start), address!(__init_array_end)),
    ] {
        while next < end {
            unsafe { core::ptr::with_exposed_provenance::<InitFn>(next).read()() };
            next += step;
        }
    }
}

#[cfg(all(feature = "c-sdk", not(feature = "shared-libc")))]
#[unsafe(no_mangle)]
unsafe extern "C" fn __saeos_start_c(stack: *const u64) -> ! {
    use core::ffi::{c_char, c_int};

    unsafe extern "C" {
        fn main(argc: c_int, argv: *mut *mut c_char, envp: *mut *mut c_char) -> c_int;
    }

    let info = unsafe { init(stack) };
    unsafe { run_initializers() };
    let envp = info.envp.cast_mut().cast();
    let status = unsafe { main(info.argc as c_int, info.argv.cast_mut().cast(), envp) };
    crate::c::exit(status)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    crate::eprintln!("panic: {}", info);
    crate::raw::exit_now(101)
}
