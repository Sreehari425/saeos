//! Futex-backed userspace synchronization primitives (`RawMutex`, `Mutex`,
//! `Condvar`, `Barrier`).

use crate::raw;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering};

/// Three-state futex mutex:
/// - `0`: unlocked
/// - `1`: locked, no known waiters
/// - `2`: locked, one or more waiters may be parked in the kernel
pub struct RawMutex {
    state: AtomicU32,
}

impl Default for RawMutex {
    fn default() -> Self {
        Self::new()
    }
}

impl RawMutex {
    pub const fn new() -> Self {
        Self {
            state: AtomicU32::new(0),
        }
    }

    #[inline]
    pub fn try_lock(&self) -> bool {
        self.state
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    #[inline]
    pub fn lock(&self) {
        if self
            .state
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            self.lock_contended();
        }
    }

    #[cold]
    fn lock_contended(&self) {
        let mut state = self.spin();
        if state == 0 {
            match self
                .state
                .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            {
                Ok(_) => return,
                Err(actual) => state = actual,
            }
        }
        loop {
            if state != 2 && self.state.swap(2, Ordering::Acquire) == 0 {
                return;
            }
            let _ = raw::futex_wait(&self.state, 2, None);
            state = self.spin();
        }
    }

    fn spin(&self) -> u32 {
        let mut spins = 40u32;
        loop {
            let state = self.state.load(Ordering::Relaxed);
            if state != 1 || spins == 0 {
                return state;
            }
            spins -= 1;
            core::hint::spin_loop();
        }
    }

    #[inline]
    pub fn unlock(&self) {
        if self.state.swap(0, Ordering::Release) == 2 {
            let _ = raw::futex_wake(&self.state, 1);
        }
    }
}

/// Mutual exclusion primitive protecting `T`.
pub struct Mutex<T: ?Sized> {
    raw: RawMutex,
    value: UnsafeCell<T>,
}

unsafe impl<T: ?Sized + Send> Send for Mutex<T> {}
unsafe impl<T: ?Sized + Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self {
            raw: RawMutex::new(),
            value: UnsafeCell::new(value),
        }
    }

    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }
}

impl<T: ?Sized> Mutex<T> {
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.raw.lock();
        MutexGuard {
            mutex: self,
            _marker: PhantomData,
        }
    }

    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.raw.try_lock().then_some(MutexGuard {
            mutex: self,
            _marker: PhantomData,
        })
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }
}

pub struct MutexGuard<'a, T: ?Sized> {
    mutex: &'a Mutex<T>,
    // `*const u8` makes `MutexGuard` `!Send` and `!Sync` by default;
    // `&'a mut T` preserves variance over `T`.
    _marker: PhantomData<(*const u8, &'a mut T)>,
}

unsafe impl<T: ?Sized + Sync> Sync for MutexGuard<'_, T> {}

impl<T: ?Sized> Deref for MutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        unsafe { &*self.mutex.value.get() }
    }
}

impl<T: ?Sized> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.mutex.value.get() }
    }
}

impl<T: ?Sized> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        self.mutex.raw.unlock();
    }
}

/// Futex-backed condition variable.
pub struct Condvar {
    seq: AtomicU32,
}

impl Default for Condvar {
    fn default() -> Self {
        Self::new()
    }
}

impl Condvar {
    pub const fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
        }
    }

    /// Atomically release `guard`, sleep until notified (or spurious wakeup),
    /// and re-acquire the mutex before returning.
    pub fn wait<'a, T: ?Sized>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        let seq = self.seq.load(Ordering::Relaxed);
        let mutex = guard.mutex;
        drop(guard);
        let _ = raw::futex_wait(&self.seq, seq, None);
        mutex.lock()
    }

    pub fn notify_one(&self) {
        self.seq.fetch_add(1, Ordering::Release);
        let _ = raw::futex_wake(&self.seq, 1);
    }

    pub fn notify_all(&self) {
        self.seq.fetch_add(1, Ordering::Release);
        let _ = raw::futex_wake(&self.seq, i32::MAX as u32);
    }
}

struct BarrierState {
    count: usize,
    generation: usize,
}

/// Reusable N-thread barrier.
pub struct Barrier {
    total: usize,
    state: Mutex<BarrierState>,
    condvar: Condvar,
}

impl Barrier {
    pub const fn new(total: usize) -> Self {
        Self {
            total,
            state: Mutex::new(BarrierState {
                count: 0,
                generation: 0,
            }),
            condvar: Condvar::new(),
        }
    }

    /// Block until `total` threads have reached the barrier. Returns `true` for
    /// exactly one thread (the leader) per generation.
    pub fn wait(&self) -> bool {
        if self.total <= 1 {
            return true;
        }
        let mut state = self.state.lock();
        let generation = state.generation;
        state.count += 1;
        if state.count >= self.total {
            state.count = 0;
            state.generation = state.generation.wrapping_add(1);
            self.condvar.notify_all();
            true
        } else {
            while state.generation == generation {
                state = self.condvar.wait(state);
            }
            false
        }
    }
}
