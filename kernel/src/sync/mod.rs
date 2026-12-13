pub mod sleep_lock;
pub mod spinlock;

pub use sleep_lock::{
    SleepMutex, SleepMutexGuard, SleepRwLock, SleepRwLockReadGuard, SleepRwLockWriteGuard,
};
#[cfg(feature = "mm-lock-debug")]
pub use spinlock::mm_lock_depth;
pub use spinlock::{IrqMutexGuard, IrqSpinMutex, MutexGuard, SpinMutex};
