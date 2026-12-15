//! The start of a C interface: the functions a C program (or a C library
//! linked in) expects, with C names and conventions: `-1` and `errno` on
//! failure, NUL-terminated strings, `malloc`'d memory.
//!
//! `memcpy`, `memmove`, `memset` and `memcmp` come from compiler-builtins
//! (built with its `mem` feature) and are callable from C as they are.
//!
//! Each function's safety contract is its C standard one (valid
//! NUL-terminated strings, buffers of the given size, `malloc`'d blocks).
#![allow(clippy::missing_safety_doc)]

use crate::c_types::{O_CREAT, mode_t, ssize_t};
use crate::errno::{Errno, check, set_errno};
use crate::raw;
use crate::startinfo::{c_string, entry};
use alloc::alloc::{Layout, alloc, dealloc, realloc as resize};
use core::ffi::{c_char, c_int, c_void};
use saeos_c_api_macros::c_api;

/// A raw result as C wants it: the value, or -1 with `errno` set.
pub(crate) fn c_result(result: i64) -> isize {
    match check(result) {
        Ok(value) => value as isize,
        Err(error) => {
            set_errno(error);
            -1
        }
    }
}

pub(crate) unsafe fn c_bytes<'a>(text: *const c_char) -> &'a [u8] {
    unsafe { c_string(text as *const u8) }
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn read(fd: c_int, buffer: *mut c_void, count: usize) -> ssize_t {
    c_result(unsafe { raw::syscall3(raw::nr::READ, fd as u64, buffer as u64, count as u64) })
        as ssize_t
}

#[c_api(header = "unistd.h")]
pub unsafe extern "C" fn write(fd: c_int, buffer: *const c_void, count: usize) -> ssize_t {
    c_result(unsafe { raw::syscall3(raw::nr::WRITE, fd as u64, buffer as u64, count as u64) })
        as ssize_t
}

pub(crate) unsafe fn open_mode(path: *const c_char, flags: c_int, mode: mode_t) -> c_int {
    c_result(unsafe { raw::syscall3(raw::nr::OPEN, path as u64, flags as u64, u64::from(mode)) })
        as c_int
}

#[c_api(header = "fcntl.h")]
pub unsafe extern "C" fn open(path: *const c_char, flags: c_int, mut args: ...) -> c_int {
    let mode = if flags & O_CREAT != 0 {
        unsafe { args.next_arg::<mode_t>() }
    } else {
        0
    };
    unsafe { open_mode(path, flags, mode) }
}

#[cfg(feature = "c-runtime")]
#[c_api(header = "unistd.h")]
pub static mut environ: *mut *mut c_char = core::ptr::null_mut();

#[c_api(header = "unistd.h")]
pub extern "C" fn close(fd: c_int) -> c_int {
    c_result(raw::close(fd as u32)) as c_int
}

/// Flush stdout and exit.
#[c_api(header = "stdlib.h")]
pub extern "C" fn exit(code: c_int) -> ! {
    #[cfg(feature = "shared-libc")]
    if let Some(base) = crate::dynamic::services() {
        (base.terminate)(code)
    }
    crate::process::exit(code)
}

/// Exit at once, without flushing.
#[c_api(header = "unistd.h")]
pub extern "C" fn _exit(code: c_int) -> ! {
    raw::exit_now(code)
}

// Store the requested size and actual alignment in the last two machine
// words before the payload. The allocation has one alignment unit of padding.
const MALLOC_ALIGN: usize = 16;

fn allocation_layout(size: usize, alignment: usize) -> Option<Layout> {
    Layout::from_size_align(size.checked_add(alignment)?, alignment).ok()
}

fn allocate_aligned(size: usize, alignment: usize) -> *mut c_void {
    let alignment = alignment.max(MALLOC_ALIGN);
    let Some(layout) = allocation_layout(size, alignment) else {
        set_errno(Errno::ENOMEM);
        return core::ptr::null_mut();
    };
    let base = unsafe { alloc(layout) };
    if base.is_null() {
        set_errno(Errno::ENOMEM);
        return base.cast();
    }
    let payload = unsafe { base.add(alignment).cast::<usize>() };
    unsafe {
        payload.sub(2).write(size);
        payload.sub(1).write(alignment);
    }
    payload.cast()
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn malloc(size: usize) -> *mut c_void {
    allocate_aligned(size, MALLOC_ALIGN)
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn aligned_alloc(alignment: usize, size: usize) -> *mut c_void {
    if !alignment.is_power_of_two() || !size.is_multiple_of(alignment) {
        set_errno(Errno::EINVAL);
        return core::ptr::null_mut();
    }
    allocate_aligned(size, alignment)
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn posix_memalign(
    output: *mut *mut c_void,
    alignment: usize,
    size: usize,
) -> c_int {
    if !alignment.is_power_of_two() || alignment < size_of::<*mut c_void>() {
        return Errno::EINVAL.0;
    }
    let saved = crate::errno::errno();
    let result = allocate_aligned(size, alignment);
    set_errno(saved);
    if result.is_null() {
        return Errno::ENOMEM.0;
    }
    unsafe { output.write(result) };
    0
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn free(block: *mut c_void) {
    if !block.is_null() {
        let payload = block.cast::<usize>();
        unsafe {
            let size = payload.sub(2).read();
            let alignment = payload.sub(1).read();
            dealloc(
                block.cast::<u8>().sub(alignment),
                allocation_layout(size, alignment).expect("malloc'd block"),
            );
        }
    }
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn calloc(count: usize, size: usize) -> *mut c_void {
    let Some(bytes) = count.checked_mul(size) else {
        set_errno(Errno::ENOMEM);
        return core::ptr::null_mut();
    };
    let block = malloc(bytes);
    if !block.is_null() {
        unsafe { core::ptr::write_bytes(block.cast::<u8>(), 0, bytes) };
    }
    block
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn realloc(block: *mut c_void, size: usize) -> *mut c_void {
    if block.is_null() {
        return malloc(size);
    }
    if size == 0 {
        unsafe { free(block) };
        return core::ptr::null_mut();
    }
    unsafe {
        let payload = block.cast::<usize>();
        let old = payload.sub(2).read();
        let alignment = payload.sub(1).read();
        let Some(new_layout) = allocation_layout(size, alignment) else {
            set_errno(Errno::ENOMEM);
            return core::ptr::null_mut();
        };
        let base = block.cast::<u8>().sub(alignment);
        let new = resize(
            base,
            allocation_layout(old, alignment).unwrap(),
            new_layout.size(),
        );
        if new.is_null() {
            set_errno(Errno::ENOMEM);
            return new.cast();
        }
        let payload = new.add(alignment).cast::<usize>();
        payload.sub(2).write(size);
        payload.sub(1).write(alignment);
        payload.cast()
    }
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strlen(text: *const c_char) -> usize {
    unsafe { c_bytes(text) }.len()
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strcmp(left: *const c_char, right: *const c_char) -> c_int {
    let (left, right) = unsafe { (c_bytes(left), c_bytes(right)) };
    match left.cmp(right) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    }
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strcpy(destination: *mut c_char, source: *const c_char) -> *mut c_char {
    unsafe {
        let source = c_bytes(source);
        core::ptr::copy_nonoverlapping(source.as_ptr(), destination as *mut u8, source.len());
        *destination.add(source.len()) = 0;
    }
    destination
}

/// The value of environment variable `name`, or NULL.
/// Static shells can supply their own implementation for shell-local variables.
#[c_api(header = "stdlib.h")]
#[cfg_attr(feature = "c-sdk", linkage = "weak")]
pub unsafe extern "C" fn getenv(name: *const c_char) -> *mut c_char {
    let name = unsafe { c_bytes(name) };
    #[cfg(feature = "c-runtime")]
    let environment = unsafe { environ }.cast::<*const u8>().cast_const();
    #[cfg(not(feature = "c-runtime"))]
    let environment = crate::env::raw_environment();
    if environment.is_null() {
        return core::ptr::null_mut();
    }
    for index in 0.. {
        let pointer = unsafe { entry(environment, index) };
        if pointer.is_null() {
            break;
        }
        let variable = unsafe { c_string(pointer) };
        if variable.len() > name.len() && variable.starts_with(name) && variable[name.len()] == b'='
        {
            return unsafe { pointer.add(name.len() + 1) }.cast_mut().cast();
        }
    }
    core::ptr::null_mut()
}

/// Write `text` and a newline to stdout (after anything buffered).
#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn puts(text: *const c_char) -> c_int {
    #[cfg(feature = "c-runtime")]
    return unsafe { crate::c_stdio::puts(text) };
    #[cfg(not(feature = "c-runtime"))]
    {
        crate::io::flush();
        let text = unsafe { c_bytes(text) };
        match crate::io::write_all(1, text).and_then(|()| crate::io::write_all(1, b"\n")) {
            Ok(()) => 0,
            Err(error) => {
                set_errno(error);
                -1
            }
        }
    }
}

#[c_api(header = "fcntl.h")]
pub unsafe extern "C" fn creat(path: *const c_char, mode: mode_t) -> c_int {
    unsafe {
        open_mode(
            path,
            crate::c_types::O_WRONLY | O_CREAT | crate::c_types::O_TRUNC,
            mode,
        )
    }
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn reallocarray(block: *mut c_void, n: usize, size: usize) -> *mut c_void {
    match n.checked_mul(size) {
        Some(bytes) => unsafe { realloc(block, bytes) },
        None => {
            set_errno(Errno::ENOMEM);
            core::ptr::null_mut()
        }
    }
}
