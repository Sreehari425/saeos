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
}

extern "C" fn thread_entry<F, T>(arg: *mut u8) -> !
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let start = unsafe { Box::from_raw(arg as *mut StartArgs<F, T>) };
    let state = start.state;
    let value = (start.func)();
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
        let _ = raw::munmap(self.stack_base, self.stack_len);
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
    let stack_len = GUARD_SIZE + DEFAULT_STACK_SIZE;
    let mapped = raw::mmap_anonymous(0, stack_len, raw::PROT_READ | raw::PROT_WRITE, 0);
    if mapped <= 0 {
        return Err(Errno::ENOMEM);
    }
    let stack_base = mapped as u64;
    if raw::mprotect(stack_base, GUARD_SIZE, raw::PROT_NONE) < 0 {
        let _ = raw::munmap(stack_base, stack_len);
        return Err(Errno::ENOMEM);
    }

    let Some(tls) = tls::alloc_block() else {
        let _ = raw::munmap(stack_base, stack_len);
        return Err(Errno::ENOMEM);
    };

    let state_ptr = Box::into_raw(Box::new(JoinState::<T> {
        tid_futex: AtomicU32::new(0),
        result: UnsafeCell::new(None),
    }));
    let tid_ptr = unsafe { (*state_ptr).tid_futex.as_ptr() };
    let start_ptr = Box::into_raw(Box::new(StartArgs {
        state: state_ptr as *const JoinState<T>,
        func: f,
    }));

    let stack_top = (stack_base + stack_len) as *mut u8;
    let raw_tid = unsafe {
        raw::clone_thread(
            THREAD_CLONE_FLAGS,
            stack_top,
            core::ptr::null_mut(),
            tid_ptr,
            tls.thread_pointer,
            thread_entry::<F, T>,
            start_ptr as *mut u8,
        )
    };
    let tid = match check(raw_tid) {
        Ok(tid) => tid,
        Err(err) => {
            unsafe {
                drop(Box::from_raw(start_ptr));
                drop(Box::from_raw(state_ptr));
            }
            tls::free_block(tls);
            let _ = raw::munmap(stack_base, stack_len);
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
