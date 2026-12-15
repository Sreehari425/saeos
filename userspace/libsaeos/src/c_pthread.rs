//! Joinable POSIX thread subset used by OpenSSL. Handles are SAEOS ABI values.
#![allow(non_camel_case_types, dead_code, clippy::missing_safety_doc)]
use crate::{
    sync::{Condvar, Mutex},
    thread,
};
use alloc::{boxed::Box, vec::Vec};
use core::{
    ffi::{c_int, c_void},
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};
use saeos_c_api_macros::c_api;

#[c_api(header = "pthread.h")]
pub type pthread_t = usize;
#[c_api(header = "pthread.h")]
pub type pthread_key_t = u32;
#[c_api(header = "pthread.h")]
pub type pthread_mutex_t = usize;
#[c_api(header = "pthread.h")]
pub type pthread_cond_t = usize;
#[c_api(header = "pthread.h")]
pub type pthread_rwlock_t = usize;
#[c_api(header = "pthread.h")]
pub type pthread_once_t = usize;
#[c_api(header = "pthread.h")]
pub type pthread_mutexattr_t = c_int;
#[c_api(header = "pthread.h")]
pub type pthread_attr_t = c_int;
#[c_api(header = "pthread.h")]
pub const PTHREAD_MUTEX_NORMAL: c_int = 0;
#[c_api(header = "pthread.h")]
pub const PTHREAD_MUTEX_RECURSIVE: c_int = 1;
#[c_api(header = "pthread.h")]
pub const PTHREAD_MUTEX_ERRORCHECK: c_int = 2;
#[c_api(header = "pthread.h")]
pub const PTHREAD_CREATE_JOINABLE: c_int = 0;
#[c_api(header = "pthread.h")]
pub const PTHREAD_CREATE_DETACHED: c_int = 1;

unsafe fn atom<'a>(p: *mut usize) -> &'a AtomicUsize {
    unsafe { AtomicUsize::from_ptr(p) }
}
unsafe fn lazy<'a, T: Default>(p: *mut usize) -> Result<&'a T, c_int> {
    if p.is_null() {
        return Err(22);
    }
    let a = unsafe { atom(p) };
    let mut v = a.load(Ordering::Acquire);
    if v == 0 {
        let new = Box::into_raw(Box::try_new(T::default()).map_err(|_| 12)?) as usize;
        match a.compare_exchange(0, new, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => v = new,
            Err(old) => {
                unsafe { drop(Box::from_raw(new as *mut T)) };
                v = old;
            }
        }
    }
    Ok(unsafe { &*(v as *const T) })
}
// Allocation errors cross the C boundary as error numbers, never unwinding.
macro_rules! get {
    ($ty:ty, $p:expr) => {
        match unsafe { lazy::<$ty>($p) } {
            Ok(value) => value,
            Err(error) => return error,
        }
    };
}
unsafe fn destroy<T>(p: *mut usize) -> c_int {
    let v = unsafe { atom(p) }.swap(0, Ordering::AcqRel);
    if v != 0 {
        unsafe { drop(Box::from_raw(v as *mut T)) };
    }
    0
}
#[derive(Default)]
struct LockState {
    owner: usize,
    depth: usize,
    kind: c_int,
}
struct CMutex {
    state: Mutex<LockState>,
    changed: Condvar,
}
#[derive(Default)]
struct CCond {
    monotonic: bool,
    seq: AtomicUsize,
}
#[derive(Default)]
struct RwState {
    readers: usize,
    writer: bool,
}
struct CRw {
    state: Mutex<RwState>,
    changed: Condvar,
}

#[c_api(header = "pthread.h")]
pub extern "C" fn pthread_self() -> pthread_t {
    thread::current_tid() as usize
}
#[c_api(header = "pthread.h")]
pub extern "C" fn pthread_equal(a: pthread_t, b: pthread_t) -> c_int {
    (a == b).into()
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_mutexattr_init(p: *mut pthread_mutexattr_t) -> c_int {
    unsafe { p.write(0) };
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_mutexattr_destroy(_p: *mut pthread_mutexattr_t) -> c_int {
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_mutexattr_settype(p: *mut pthread_mutexattr_t, k: c_int) -> c_int {
    if !(0..=2).contains(&k) {
        return 22;
    }
    unsafe { p.write(k) };
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_mutexattr_gettype(
    p: *const pthread_mutexattr_t,
    k: *mut c_int,
) -> c_int {
    if p.is_null() || k.is_null() {
        return 22;
    }
    unsafe { k.write(*p) };
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_mutex_init(
    p: *mut pthread_mutex_t,
    a: *const pthread_mutexattr_t,
) -> c_int {
    let kind = if a.is_null() { 0 } else { unsafe { *a } };
    if !(0..=2).contains(&kind) {
        return 22;
    }
    let m = CMutex::default();
    m.state.lock().kind = kind;
    let Ok(m) = Box::try_new(m) else {
        return 12;
    };
    unsafe { p.write(Box::into_raw(m) as usize) };
    0
}
unsafe fn lock(p: *mut pthread_mutex_t, try_only: bool) -> c_int {
    let m = get!(CMutex, p);
    let mut s = m.state.lock();
    let id = pthread_self();
    if s.owner == id {
        if s.kind == 1 {
            let Some(depth) = s.depth.checked_add(1) else {
                return 11;
            };
            s.depth = depth;
            return 0;
        }
        if s.kind == 2 {
            return if try_only { 16 } else { 35 };
        }
    }
    while s.owner != 0 {
        if try_only {
            return 16;
        }
        s = m.changed.wait(s);
    }
    s.owner = id;
    s.depth = 1;
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_mutex_lock(p: *mut pthread_mutex_t) -> c_int {
    unsafe { lock(p, false) }
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_mutex_trylock(p: *mut pthread_mutex_t) -> c_int {
    unsafe { lock(p, true) }
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_mutex_unlock(p: *mut pthread_mutex_t) -> c_int {
    let m = get!(CMutex, p);
    let mut s = m.state.lock();
    if s.owner != pthread_self() {
        return 1;
    }
    s.depth -= 1;
    if s.depth == 0 {
        s.owner = 0;
        m.changed.notify_one();
    }
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_mutex_destroy(p: *mut pthread_mutex_t) -> c_int {
    if unsafe { atom(p) }.load(Ordering::Acquire) != 0 && get!(CMutex, p).state.lock().owner != 0 {
        return 16;
    }
    unsafe { destroy::<CMutex>(p) }
}
#[c_api(header = "pthread.h")]
pub type pthread_condattr_t = c_int;

#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_condattr_init(attr: *mut pthread_condattr_t) -> c_int {
    unsafe { attr.write(0) };
    0
}

#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_condattr_setclock(
    attr: *mut pthread_condattr_t,
    clock: c_int,
) -> c_int {
    if !matches!(clock, 0 | 1) {
        return 22;
    }
    unsafe { attr.write(clock) };
    0
}

#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_condattr_destroy(attr: *mut pthread_condattr_t) -> c_int {
    unsafe { attr.write(-1) };
    0
}

#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_cond_init(
    p: *mut pthread_cond_t,
    a: *const pthread_condattr_t,
) -> c_int {
    let clock = if a.is_null() { 0 } else { unsafe { a.read() } };
    let handle = match clock {
        0 => 0,
        1 => match Box::try_new(CCond {
            monotonic: true,
            seq: AtomicUsize::new(0),
        }) {
            Ok(cond) => Box::into_raw(cond) as usize,
            Err(_) => return 12,
        },
        _ => return 22,
    };
    unsafe { p.write(handle) };
    0
}

#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_cond_destroy(p: *mut pthread_cond_t) -> c_int {
    unsafe { destroy::<CCond>(p) }
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_cond_broadcast(p: *mut pthread_cond_t) -> c_int {
    let c = get!(CCond, p);
    c.seq.fetch_add(1, Ordering::Release);
    unsafe {
        crate::raw::syscall3(
            crate::raw::nr::FUTEX,
            c.seq.as_ptr() as u64,
            129,
            i32::MAX as u64,
        )
    };
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_cond_signal(p: *mut pthread_cond_t) -> c_int {
    let c = get!(CCond, p);
    c.seq.fetch_add(1, Ordering::Release);
    unsafe { crate::raw::syscall3(crate::raw::nr::FUTEX, c.seq.as_ptr() as u64, 129, 1) };
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_cond_wait(
    p: *mut pthread_cond_t,
    m: *mut pthread_mutex_t,
) -> c_int {
    let c = get!(CCond, p);
    let seq = c.seq.load(Ordering::Acquire);
    let e = unsafe { pthread_mutex_unlock(m) };
    if e != 0 {
        return e;
    }
    unsafe {
        crate::raw::syscall6(
            crate::raw::nr::FUTEX,
            [c.seq.as_ptr() as u64, 128, seq as u32 as u64, 0, 0, 0],
        )
    };
    unsafe { pthread_mutex_lock(m) }
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_rwlock_init(p: *mut pthread_rwlock_t, a: *const c_void) -> c_int {
    if !a.is_null() {
        return 95;
    }
    unsafe { p.write(0) };
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_rwlock_rdlock(p: *mut pthread_rwlock_t) -> c_int {
    let r = get!(CRw, p);
    let mut s = r.state.lock();
    while s.writer {
        s = r.changed.wait(s)
    }
    s.readers += 1;
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_rwlock_wrlock(p: *mut pthread_rwlock_t) -> c_int {
    let r = get!(CRw, p);
    let mut s = r.state.lock();
    while s.writer || s.readers != 0 {
        s = r.changed.wait(s)
    }
    s.writer = true;
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_rwlock_unlock(p: *mut pthread_rwlock_t) -> c_int {
    let r = get!(CRw, p);
    let mut s = r.state.lock();
    if s.writer {
        s.writer = false
    } else if s.readers != 0 {
        s.readers -= 1
    } else {
        return 1;
    }
    r.changed.notify_all();
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_rwlock_destroy(p: *mut pthread_rwlock_t) -> c_int {
    if unsafe { atom(p) }.load(Ordering::Acquire) != 0 {
        let s = get!(CRw, p).state.lock();
        if s.writer || s.readers != 0 {
            return 16;
        }
    }
    unsafe { destroy::<CRw>(p) }
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_once(p: *mut pthread_once_t, init: extern "C" fn()) -> c_int {
    let a = unsafe { atom(p) };
    if a.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        init();
        a.store(2, Ordering::Release)
    } else {
        while a.load(Ordering::Acquire) != 2 {
            thread::yield_now()
        }
    }
    0
}
// Keep a destructor callable through concurrent key deletion. The last
// reference is dropped outside KEYS because unloading can run finalizers.
struct KeyDestructor(extern "C" fn(*mut c_void));
#[cfg(feature = "shared-libc")]
impl Drop for KeyDestructor {
    fn drop(&mut self) {
        (crate::dynamic::api().pin)(self.0 as usize, false);
    }
}

struct Key {
    id: u32,
    destructor: Option<alloc::sync::Arc<KeyDestructor>>,
}
static KEYS: Mutex<(u32, Vec<Key>)> = Mutex::new((0, Vec::new()));
#[thread_local]
static mut VALUES: Vec<(u32, usize)> = Vec::new();
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_key_create(
    p: *mut pthread_key_t,
    d: Option<extern "C" fn(*mut c_void)>,
) -> c_int {
    #[cfg(feature = "shared-libc")]
    if let Some(base) = crate::dynamic::services() {
        return unsafe { (base.key)(p, d) };
    }

    let destructor = if let Some(callback) = d {
        #[cfg(feature = "shared-libc")]
        (crate::dynamic::api().pin)(callback as usize, true);
        let Ok(owner) = alloc::sync::Arc::try_new(KeyDestructor(callback)) else {
            return 12;
        };
        Some(owner)
    } else {
        None
    };
    let mut k = KEYS.lock();
    if k.1.len() >= 128 || k.0 == u32::MAX {
        return 11;
    }
    if k.1.try_reserve(1).is_err() {
        return 12;
    }
    k.0 += 1;
    let id = k.0;
    k.1.push(Key { id, destructor });
    unsafe { p.write(id) };
    0
}
#[c_api(header = "pthread.h")]
pub extern "C" fn pthread_key_delete(id: pthread_key_t) -> c_int {
    #[cfg(feature = "shared-libc")]
    if let Some(base) = crate::dynamic::services() {
        return (base.delete)(id);
    }

    let mut k = KEYS.lock();
    let Some(i) = k.1.iter().position(|k| k.id == id) else {
        return 22;
    };
    let key = k.1.remove(i);
    drop(k);
    drop(key);
    0
}
#[c_api(header = "pthread.h")]
pub extern "C" fn pthread_getspecific(id: pthread_key_t) -> *mut c_void {
    #[cfg(feature = "shared-libc")]
    if let Some(base) = crate::dynamic::services() {
        return (base.get)(id);
    }

    if !KEYS.lock().1.iter().any(|k| k.id == id) {
        return ptr::null_mut();
    }
    let values = &raw const VALUES;
    unsafe { (&*values).iter().find(|v| v.0 == id).map_or(0, |v| v.1) as *mut c_void }
}
#[c_api(header = "pthread.h")]
pub extern "C" fn pthread_setspecific(id: pthread_key_t, value: *const c_void) -> c_int {
    #[cfg(feature = "shared-libc")]
    if let Some(base) = crate::dynamic::services() {
        return (base.set)(id, value);
    }

    let keys = KEYS.lock();
    if !keys.1.iter().any(|k| k.id == id) {
        return 22;
    }
    let values = &raw mut VALUES;
    let v = unsafe { &mut *values };
    // Deleted keys cannot retain unbounded per-thread storage across reuse.
    v.retain(|v| keys.1.iter().any(|k| k.id == v.0));
    if let Some(v) = v.iter_mut().find(|v| v.0 == id) {
        v.1 = value as usize
    } else {
        if v.try_reserve(1).is_err() {
            return 12;
        }
        v.push((id, value as usize))
    }
    0
}
pub(crate) fn cleanup() {
    for _ in 0..4 {
        let pointer = &raw mut VALUES;
        let values = unsafe { core::mem::take(&mut *pointer) };
        if values.is_empty() {
            break;
        }
        for (id, value) in values {
            let d = KEYS
                .lock()
                .1
                .iter()
                .find(|k| k.id == id)
                .and_then(|k| k.destructor.clone());
            if value != 0
                && let Some(d) = d
            {
                (d.0)(value as *mut c_void);
            }
        }
    }
    unsafe { VALUES = Vec::new() };
}
static THREADS: Mutex<Vec<(usize, thread::JoinHandle<usize>)>> = Mutex::new(Vec::new());
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_create(
    p: *mut pthread_t,
    a: *const pthread_attr_t,
    start: extern "C" fn(*mut c_void) -> *mut c_void,
    arg: *mut c_void,
) -> c_int {
    #[cfg(feature = "shared-libc")]
    if let Some(base) = crate::dynamic::services() {
        return unsafe { (base.create)(p, a, start, arg) };
    }

    if !a.is_null() && unsafe { *a } != 0 {
        return 95;
    }
    #[cfg(feature = "shared-libc")]
    let mut entry = EntryPin(start as usize);
    #[cfg(feature = "shared-libc")]
    (crate::dynamic::api().pin)(entry.0, true);
    let mut threads = THREADS.lock();
    if threads.try_reserve(1).is_err() {
        return 12;
    }
    let arg = arg as usize;
    match thread::spawn_c(start, arg) {
        Ok(h) => {
            let id = h.tid() as usize;
            #[cfg(feature = "shared-libc")]
            {
                entry.0 = 0;
            }
            threads.push((id, h));
            unsafe { p.write(id) };
            0
        }
        Err(e) => e.0,
    }
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_join(id: pthread_t, result: *mut *mut c_void) -> c_int {
    #[cfg(feature = "shared-libc")]
    if let Some(base) = crate::dynamic::services() {
        return unsafe { (base.join)(id, result) };
    }

    if id == pthread_self() {
        return 35;
    }
    let h = {
        let mut t = THREADS.lock();
        let Some(i) = t.iter().position(|v| v.0 == id) else {
            return 3;
        };
        t.swap_remove(i).1
    };
    let value = h.join();
    if !result.is_null() {
        unsafe { result.write(value as *mut c_void) }
    }
    0
}

impl Default for CMutex {
    fn default() -> Self {
        Self {
            state: Mutex::new(LockState::default()),
            changed: Condvar::new(),
        }
    }
}
impl Default for CRw {
    fn default() -> Self {
        Self {
            state: Mutex::new(RwState::default()),
            changed: Condvar::new(),
        }
    }
}

#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_cond_timedwait(
    p: *mut pthread_cond_t,
    m: *mut pthread_mutex_t,
    deadline: *const crate::c_types::Timespec,
) -> c_int {
    let d = unsafe { &*deadline };
    if d.tv_sec < 0 || !(0..1_000_000_000).contains(&d.tv_nsec) {
        return 22;
    }
    let target = (d.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(d.tv_nsec as u64);
    let c = get!(CCond, p);
    let now = if c.monotonic {
        crate::time::now()
    } else {
        match crate::time::realtime() {
            Ok(n) => n,
            Err(e) => return e.0,
        }
    };
    let seq = c.seq.load(Ordering::Acquire);
    let e = unsafe { pthread_mutex_unlock(m) };
    if e != 0 {
        return e;
    }
    let result = if now >= target {
        110
    } else {
        let remaining = target - now;
        let timeout = crate::c_types::Timespec {
            tv_sec: (remaining / 1_000_000_000) as i64,
            tv_nsec: (remaining % 1_000_000_000) as i64,
        };
        let r = unsafe {
            crate::raw::syscall6(
                crate::raw::nr::FUTEX,
                [
                    c.seq.as_ptr() as u64,
                    128,
                    seq as u32 as u64,
                    &raw const timeout as u64,
                    0,
                    0,
                ],
            )
        };
        if r == -110 { 110 } else { 0 }
    };
    let e = unsafe { pthread_mutex_lock(m) };
    if e != 0 { e } else { result }
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_attr_init(p: *mut pthread_attr_t) -> c_int {
    unsafe { p.write(0) };
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_attr_destroy(_p: *mut pthread_attr_t) -> c_int {
    0
}
#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_attr_setdetachstate(p: *mut pthread_attr_t, v: c_int) -> c_int {
    if v != 0 {
        return 95;
    }
    unsafe { p.write(0) };
    0
}

#[c_api(header = "pthread.h")]
pub extern "C" fn pthread_exit(value: *mut c_void) -> ! {
    #[cfg(feature = "shared-libc")]
    if let Some(base) = crate::dynamic::services() {
        (base.exit)(value)
    }

    thread::exit_c(value as usize)
}

#[c_api(header = "pthread.h")]
pub extern "C" fn pthread_detach(_thread: pthread_t) -> c_int {
    crate::errno::Errno::ENOTSUP.0
}

#[cfg(feature = "shared-libc")]
struct EntryPin(usize);
#[cfg(feature = "shared-libc")]
impl Drop for EntryPin {
    fn drop(&mut self) {
        if self.0 != 0 {
            (crate::dynamic::api().pin)(self.0, false)
        }
    }
}

#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_rwlock_tryrdlock(p: *mut pthread_rwlock_t) -> c_int {
    let r = get!(CRw, p);
    let Some(mut state) = r.state.try_lock() else {
        return 16;
    };
    if state.writer {
        return 16;
    }
    state.readers += 1;
    0
}

#[c_api(header = "pthread.h")]
pub unsafe extern "C" fn pthread_rwlock_trywrlock(p: *mut pthread_rwlock_t) -> c_int {
    let r = get!(CRw, p);
    let Some(mut state) = r.state.try_lock() else {
        return 16;
    };
    if state.writer || state.readers != 0 {
        return 16;
    }
    state.writer = true;
    0
}
