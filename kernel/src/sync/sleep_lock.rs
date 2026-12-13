//! Blocking (sleeping) synchronization primitives for filesystem and block I/O.
//!
//! Unlike [`super::SpinMutex`], a task contending on [`SleepMutex`] or
//! [`SleepRwLock`] yields the CPU via [`crate::scheduler::wait_event`] instead
//! of spinning, making them safe to hold across disk I/O and page faults.
//!
//! Because they may sleep on contention, they must never be acquired from
//! interrupt context or while holding an [`super::IrqSpinMutex`].

use crate::scheduler::{wait_event, wake_all, wake_one};
use crate::sync::IrqSpinMutex;
use crate::task::{DYNAMIC_WAIT_ID_BASE, WaitQueue};
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};

/// A sleeping mutual-exclusion lock.
pub struct SleepMutex<T> {
    locked: AtomicBool,
    wait: IrqSpinMutex<WaitQueue>,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Send for SleepMutex<T> {}
unsafe impl<T: Send> Sync for SleepMutex<T> {}

pub struct SleepMutexGuard<'a, T: 'a> {
    mutex: &'a SleepMutex<T>,
}

impl<T> SleepMutex<T> {
    pub const fn new(data: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            wait: IrqSpinMutex::new(WaitQueue::new(DYNAMIC_WAIT_ID_BASE)),
            data: UnsafeCell::new(data),
        }
    }

    pub fn try_lock(&self) -> Option<SleepMutexGuard<'_, T>> {
        self.locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| SleepMutexGuard { mutex: self })
    }

    pub fn lock(&self) -> SleepMutexGuard<'_, T> {
        if let Some(guard) = self.try_lock() {
            return guard;
        }
        debug_assert!(
            crate::arch::x86_64::cpu::interrupts_enabled(),
            "SleepMutex::lock contended with interrupts disabled"
        );
        wait_event(&self.wait, || {
            self.locked
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        });
        SleepMutexGuard { mutex: self }
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.data.get_mut()
    }
}

impl<T> Deref for SleepMutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T> DerefMut for SleepMutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<T> Drop for SleepMutexGuard<'_, T> {
    fn drop(&mut self) {
        self.mutex.locked.store(false, Ordering::Release);
        wake_one(&self.mutex.wait);
    }
}

/// A writer-preferring sleeping reader-writer lock.
///
/// `state`: `0` = unlocked, `-1` = write-locked, `> 0` = active reader count.
pub struct SleepRwLock<T> {
    state: AtomicIsize,
    waiting_writers: AtomicUsize,
    wait: IrqSpinMutex<WaitQueue>,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Send for SleepRwLock<T> {}
unsafe impl<T: Send + Sync> Sync for SleepRwLock<T> {}

pub struct SleepRwLockReadGuard<'a, T: 'a> {
    lock: &'a SleepRwLock<T>,
}

pub struct SleepRwLockWriteGuard<'a, T: 'a> {
    lock: &'a SleepRwLock<T>,
}

impl<T> SleepRwLock<T> {
    pub const fn new(data: T) -> Self {
        Self {
            state: AtomicIsize::new(0),
            waiting_writers: AtomicUsize::new(0),
            wait: IrqSpinMutex::new(WaitQueue::new(DYNAMIC_WAIT_ID_BASE)),
            data: UnsafeCell::new(data),
        }
    }

    fn try_acquire_read(&self, respect_writers: bool) -> bool {
        if respect_writers && self.waiting_writers.load(Ordering::Acquire) != 0 {
            return false;
        }
        let mut current = self.state.load(Ordering::Acquire);
        loop {
            if current < 0 || current == isize::MAX {
                return false;
            }
            if respect_writers && self.waiting_writers.load(Ordering::Acquire) != 0 {
                return false;
            }
            match self.state.compare_exchange_weak(
                current,
                current + 1,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }

    pub fn try_read(&self) -> Option<SleepRwLockReadGuard<'_, T>> {
        self.try_acquire_read(true)
            .then_some(SleepRwLockReadGuard { lock: self })
    }

    pub fn read(&self) -> SleepRwLockReadGuard<'_, T> {
        if let Some(guard) = self.try_read() {
            return guard;
        }
        debug_assert!(
            crate::arch::x86_64::cpu::interrupts_enabled(),
            "SleepRwLock::read contended with interrupts disabled"
        );
        wait_event(&self.wait, || self.try_acquire_read(true));
        SleepRwLockReadGuard { lock: self }
    }

    pub fn try_write(&self) -> Option<SleepRwLockWriteGuard<'_, T>> {
        self.state
            .compare_exchange(0, -1, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| SleepRwLockWriteGuard { lock: self })
    }

    pub fn write(&self) -> SleepRwLockWriteGuard<'_, T> {
        if let Some(guard) = self.try_write() {
            return guard;
        }
        debug_assert!(
            crate::arch::x86_64::cpu::interrupts_enabled(),
            "SleepRwLock::write contended with interrupts disabled"
        );
        self.waiting_writers.fetch_add(1, Ordering::AcqRel);
        wait_event(&self.wait, || {
            self.state
                .compare_exchange(0, -1, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        });
        self.waiting_writers.fetch_sub(1, Ordering::Release);
        SleepRwLockWriteGuard { lock: self }
    }
}

impl<T> Deref for SleepRwLockReadGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> Drop for SleepRwLockReadGuard<'_, T> {
    fn drop(&mut self) {
        if self.lock.state.fetch_sub(1, Ordering::Release) == 1 {
            wake_all(&self.lock.wait);
        }
    }
}

impl<T> Deref for SleepRwLockWriteGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for SleepRwLockWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for SleepRwLockWriteGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.state.store(0, Ordering::Release);
        wake_all(&self.lock.wait);
    }
}
