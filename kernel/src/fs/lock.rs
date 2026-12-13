//! The filesystem's locks:
//! - [`Mutex`]: short-lived `SpinMutex` (never held across disk I/O),
//! - [`SleepMutex`] / [`SleepRwLock`]: blocking locks safe to hold across I/O,
//!   or their `std::sync` equivalents in the host model.

#[cfg(not(host_model))]
pub use crate::sync::{
    MutexGuard, SleepMutex, SleepMutexGuard, SleepRwLock, SleepRwLockReadGuard,
    SleepRwLockWriteGuard, SpinMutex as Mutex,
};

#[cfg(host_model)]
pub struct Mutex<T>(std::sync::Mutex<T>);

#[cfg(host_model)]
pub type MutexGuard<'a, T> = std::sync::MutexGuard<'a, T>;

#[cfg(host_model)]
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }

    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.0.try_lock().ok()
    }
}

#[cfg(host_model)]
pub type SleepMutex<T> = Mutex<T>;

#[cfg(host_model)]
pub type SleepMutexGuard<'a, T> = MutexGuard<'a, T>;

#[cfg(host_model)]
pub struct SleepRwLock<T>(std::sync::RwLock<T>);

#[cfg(host_model)]
pub type SleepRwLockReadGuard<'a, T> = std::sync::RwLockReadGuard<'a, T>;

#[cfg(host_model)]
pub type SleepRwLockWriteGuard<'a, T> = std::sync::RwLockWriteGuard<'a, T>;

#[cfg(host_model)]
impl<T> SleepRwLock<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::RwLock::new(value))
    }

    pub fn read(&self) -> SleepRwLockReadGuard<'_, T> {
        self.0
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn try_read(&self) -> Option<SleepRwLockReadGuard<'_, T>> {
        self.0.try_read().ok()
    }

    pub fn write(&self) -> SleepRwLockWriteGuard<'_, T> {
        self.0
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn try_write(&self) -> Option<SleepRwLockWriteGuard<'_, T>> {
        self.0.try_write().ok()
    }
}
