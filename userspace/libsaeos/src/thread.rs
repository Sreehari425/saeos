//! Preemptive userspace threads (`spawn`, `JoinHandle`, `current_tid`,
//! `yield_now`).
//!
//! Each spawned thread gets a 128 KiB stack preceded by a 4 KiB `PROT_NONE`
//! guard page and its own Variant II TLS block (giving it an isolated `errno`
//! and `#[thread_local]` statics).

use crate::errno::{Errno, Result, check};
use crate::raw;
use crate::tls::{self, TlsBlock};
use alloc::boxed::Box;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, Ordering, fence};

const PAGE_SIZE: u64 = 4096;
const DEFAULT_STACK_SIZE: u64 = 128 * 1024;
const GUARD_SIZE: u64 = PAGE_SIZE;

const THREAD_CLONE_FLAGS: u64 = raw::CLONE_VM
    | raw::CLONE_FS
    | raw::CLONE_FILES
    | raw::CLONE_SIGHAND
    | raw::CLONE_THREAD
    | raw::CLONE_SYSVSEM
    | raw::CLONE_SETTLS
    | raw::CLONE_CHILD_SETTID
    | raw::CLONE_CHILD_CLEARTID;

struct JoinState<T> {
    tid_futex: AtomicU32,
    result: UnsafeCell<Option<T>>,
}

unsafe impl<T: Send> Sync for JoinState<T> {}

struct StartArgs<F, T> {
    state: *const JoinState<T>,
    func: F,
    publish_exit: Option<unsafe fn(*mut core::ffi::c_void, usize)>,
}

extern "C" fn thread_entry<F, T>(arg: *mut u8) -> !
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    // Move the closure out and release its launch allocation before invoking
    // foreign code, which may terminate using pthread_exit without unwinding.
    let pointer = arg.cast::<StartArgs<F, T>>();
    let StartArgs {
        state,
        func,
        publish_exit,
    } = unsafe { pointer.read() };
    unsafe {
        alloc::alloc::dealloc(
            pointer.cast(),
            core::alloc::Layout::new::<StartArgs<F, T>>(),
        )
    };
    #[cfg(feature = "c-runtime")]
    unsafe {
        C_EXIT = publish_exit.map(|publish| (state.cast_mut().cast(), publish))
    };
    #[cfg(not(feature = "c-runtime"))]
    let _ = publish_exit;
    let value = func();
    #[cfg(feature = "c-runtime")]
    crate::c_pthread::cleanup();
    #[cfg(feature = "shared-libc")]
    crate::dynamic::cleanup();
    unsafe {
        *(*state).result.get() = Some(value);
    }
    fence(Ordering::Release);
    raw::exit_thread(0);
}

/// Handle to a spawned userspace thread.
///
/// Calling [`JoinHandle::join`] blocks until the thread finishes, reclaims its
/// user stack and TLS block, and returns its value. Dropping the handle without
/// joining detaches the thread (leaving its resources alive for the lifetime of
/// the process).
pub struct JoinHandle<T> {
    tid: u64,
    // Raw pointer (from `Box::into_raw`) rather than `Box` so moving
    // `JoinHandle` never asserts exclusive `noalias` ownership while the child
    // thread and kernel hold pointers into `JoinState`.
    state: *mut JoinState<T>,
    stack_base: u64,
    stack_len: u64,
    tls: TlsBlock,
}

unsafe impl<T: Send> Send for JoinHandle<T> {}

impl<T> JoinHandle<T> {
    /// The kernel thread ID (`gettid`) of the spawned thread.
    pub fn tid(&self) -> u64 {
        self.tid
    }

    /// Block until this thread exits, free its stack and TLS block, and return
    /// its result.
    pub fn join(mut self) -> T {
        let state_ptr = self.state;
        assert!(!state_ptr.is_null(), "thread already joined");
        self.state = core::ptr::null_mut();

        let futex = unsafe { &(*state_ptr).tid_futex };
        loop {
            let tid = futex.load(Ordering::Acquire);
            if tid == 0 {
                break;
            }
            let _ = raw::futex_wait(futex, tid, None);
        }
        // The kernel has already zeroed `tid_futex` in `exit_thread`; the
        // thread will never return to Ring 3 or touch its stack/TLS/state
        // again, so reclaiming unique ownership via `Box::from_raw` is sound.
        let state = unsafe { Box::from_raw(state_ptr) };
        let value = state
            .result
            .into_inner()
            .expect("thread exited without storing a result");
        tls::free_block(self.tls);
        let _ = unmap_stack(self.stack_base, self.stack_len);
        value
    }
}

impl<T> Drop for JoinHandle<T> {
    fn drop(&mut self) {
        // Detached: leave `self.state` (the `clear_child_tid` target) allocated
        // for process lifetime without asserting `Box` exclusivity.
        self.state = core::ptr::null_mut();
    }
}

/// Spawn a new preemptive userspace thread executing `f`.
pub fn spawn<F, T>(f: F) -> Result<JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    spawn_inner(f, None)
}

fn spawn_inner<F, T>(
    f: F,
    publish_exit: Option<unsafe fn(*mut core::ffi::c_void, usize)>,
) -> Result<JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    #[cfg(feature = "runtime-test-hooks")]
    if crate::test_hooks::thread_stage(1) {
        return Err(Errno::ENOMEM);
    }
    let stack_len = GUARD_SIZE + DEFAULT_STACK_SIZE;
    let mapped = raw::mmap_anonymous(0, stack_len, raw::PROT_READ | raw::PROT_WRITE, 0);
    if mapped <= 0 {
        return Err(Errno::ENOMEM);
    }
    let stack_base = mapped as u64;
    #[cfg(feature = "runtime-test-hooks")]
    crate::test_hooks::mapping(1);
    #[cfg(feature = "runtime-test-hooks")]
    let fail_guard = crate::test_hooks::thread_stage(2);
    #[cfg(not(feature = "runtime-test-hooks"))]
    let fail_guard = false;
    if fail_guard || raw::mprotect(stack_base, GUARD_SIZE, raw::PROT_NONE) < 0 {
        let _ = unmap_stack(stack_base, stack_len);
        return Err(Errno::ENOMEM);
    }

    #[cfg(feature = "runtime-test-hooks")]
    let block = if crate::test_hooks::thread_stage(3) {
        None
    } else {
        tls::alloc_block()
    };
    #[cfg(not(feature = "runtime-test-hooks"))]
    let block = tls::alloc_block();
    let Some(tls) = block else {
        let _ = unmap_stack(stack_base, stack_len);
        return Err(Errno::ENOMEM);
    };

    let state = match Box::try_new(JoinState::<T> {
        tid_futex: AtomicU32::new(0),
        result: UnsafeCell::new(None),
    }) {
        Ok(state) => state,
        Err(_) => {
            tls::free_block(tls);
            let _ = unmap_stack(stack_base, stack_len);
            return Err(Errno::ENOMEM);
        }
    };
    let state_ptr = Box::into_raw(state);
    let tid_ptr = unsafe { (*state_ptr).tid_futex.as_ptr() };
    let start = match Box::try_new(StartArgs {
        state: state_ptr as *const JoinState<T>,
        func: f,
        publish_exit,
    }) {
        Ok(start) => start,
        Err(_) => {
            unsafe { drop(Box::from_raw(state_ptr)) };
            tls::free_block(tls);
            let _ = unmap_stack(stack_base, stack_len);
            return Err(Errno::ENOMEM);
        }
    };
    let start_ptr = Box::into_raw(start);

    let stack_top = (stack_base + stack_len) as *mut u8;
    #[cfg(feature = "runtime-test-hooks")]
    let fail_clone = crate::test_hooks::thread_stage(4);
    #[cfg(not(feature = "runtime-test-hooks"))]
    let fail_clone = false;
    let raw_tid = if fail_clone {
        -12
    } else {
        unsafe {
            raw::clone_thread(
                THREAD_CLONE_FLAGS,
                stack_top,
                core::ptr::null_mut(),
                tid_ptr,
                tls.thread_pointer,
                thread_entry::<F, T>,
                start_ptr as *mut u8,
            )
        }
    };
    let tid = match check(raw_tid) {
        Ok(tid) => tid,
        Err(err) => {
            unsafe {
                drop(Box::from_raw(start_ptr));
                drop(Box::from_raw(state_ptr));
            }
            tls::free_block(tls);
            let _ = unmap_stack(stack_base, stack_len);
            return Err(err);
        }
    };

    Ok(JoinHandle {
        tid,
        state: state_ptr,
        stack_base,
        stack_len,
        tls,
    })
}

/// The calling thread's kernel thread ID (`gettid`).
pub fn current_tid() -> u64 {
    raw::gettid().max(0) as u64
}

/// Voluntarily yield the current CPU slice to the scheduler.
pub fn yield_now() {
    let _ = raw::sched_yield();
}

#[cfg(feature = "c-runtime")]
type ExitPublisher = unsafe fn(*mut core::ffi::c_void, usize);
#[cfg(feature = "c-runtime")]
#[thread_local]
static mut C_EXIT: Option<(*mut core::ffi::c_void, ExitPublisher)> = None;

#[cfg(feature = "c-runtime")]
pub(crate) fn spawn_c(
    start: extern "C" fn(*mut core::ffi::c_void) -> *mut core::ffi::c_void,
    arg: usize,
) -> Result<JoinHandle<usize>> {
    unsafe fn publish(state: *mut core::ffi::c_void, value: usize) {
        unsafe { *(*state.cast::<JoinState<usize>>()).result.get() = Some(value) };
    }
    spawn_inner(
        move || {
            #[cfg(feature = "shared-libc")]
            unsafe {
                crate::dynamic::ENTRY = start as usize;
            }
            start(arg as *mut core::ffi::c_void) as usize
        },
        Some(publish),
    )
}

/// Foreign thread exit must not bypass live Rust frames owning resources.
#[cfg(feature = "c-runtime")]
pub(crate) fn exit_c(value: usize) -> ! {
    crate::c_pthread::cleanup();
    #[cfg(feature = "shared-libc")]
    crate::dynamic::cleanup();
    if let Some((state, publish)) = unsafe { C_EXIT } {
        unsafe { publish(state, value) }
    }
    fence(Ordering::Release);
    raw::exit_thread(0)
}

fn unmap_stack(base: u64, length: u64) -> i64 {
    #[cfg(feature = "runtime-test-hooks")]
    crate::test_hooks::mapping(-1);
    raw::munmap(base, length)
}
