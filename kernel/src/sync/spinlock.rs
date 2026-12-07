use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[cfg(feature = "mm-lock-debug")]
static MM_LOCK_DEPTH: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "mm-lock-debug")]
pub fn mm_lock_depth() -> usize {
    MM_LOCK_DEPTH.load(Ordering::Acquire)
}

/// A lightweight spinlock mutex suitable for bare-metal `#![no_std]` environments.
///
/// Only for state that interrupt handlers never touch. On a single CPU, an
/// interrupt that arrives while a task holds the lock and then tries to take
/// it spins forever; any lock an interrupt handler takes must be an
/// [`IrqSpinMutex`].
pub struct SpinMutex<T> {
    lock: AtomicBool,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for SpinMutex<T> {}
unsafe impl<T: Send> Send for SpinMutex<T> {}

pub struct MutexGuard<'a, T: 'a> {
    lock: &'a AtomicBool,
    data: &'a mut T,
}

/// Spinlock for MM state that may be touched from interrupt context. The
/// previous interrupt-enable state is restored when the guard is dropped.
pub struct IrqSpinMutex<T> {
    lock: AtomicBool,
    owner_cpu: AtomicUsize,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for IrqSpinMutex<T> {}
unsafe impl<T: Send> Send for IrqSpinMutex<T> {}

pub struct IrqMutexGuard<'a, T: 'a> {
    lock: &'a AtomicBool,
    owner_cpu: &'a AtomicUsize,
    data: &'a mut T,
    interrupts_enabled: bool,
}

impl<T> IrqSpinMutex<T> {
    pub const fn new(data: T) -> Self {
        Self {
            lock: AtomicBool::new(false),
            owner_cpu: AtomicUsize::new(usize::MAX),
            data: UnsafeCell::new(data),
        }
    }

    pub fn is_locked(&self) -> bool {
        self.lock.load(Ordering::Acquire)
    }

    /// True if this mutex is currently held by the calling CPU.
    ///
    /// Interrupts are disabled across the load of `owner_cpu` and `cpu_index()`
    /// so preemption + cross-CPU migration between the two reads cannot trigger
    /// a false positive.
    pub fn is_held_by_current_cpu(&self) -> bool {
        let interrupts_enabled = crate::arch::x86_64::cpu::interrupts_enabled();
        crate::arch::x86_64::cpu::cli();
        let held =
            self.owner_cpu.load(Ordering::Acquire) == crate::arch::x86_64::percpu::cpu_index();
        if interrupts_enabled {
            crate::arch::x86_64::cpu::sti();
        }
        held
    }

    pub fn try_lock(&self) -> Option<IrqMutexGuard<'_, T>> {
        let interrupts_enabled = crate::arch::x86_64::cpu::interrupts_enabled();
        crate::arch::x86_64::cpu::cli();
        match self
            .lock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        {
            Ok(_) => {
                self.owner_cpu
                    .store(crate::arch::x86_64::percpu::cpu_index(), Ordering::Release);
                Some(IrqMutexGuard {
                    lock: &self.lock,
                    owner_cpu: &self.owner_cpu,
                    data: unsafe { &mut *self.data.get() },
                    interrupts_enabled,
                })
                .inspect(|_| {
                    #[cfg(feature = "mm-lock-debug")]
                    MM_LOCK_DEPTH.fetch_add(1, Ordering::AcqRel);
                })
            }
            Err(_) => {
                if interrupts_enabled {
                    crate::arch::x86_64::cpu::sti();
                }
                None
            }
        }
    }

    pub fn lock(&self) -> IrqMutexGuard<'_, T> {
        debug_assert!(
            !self.is_held_by_current_cpu() || crate::fatal::panicking(),
            "IrqSpinMutex recursive self-deadlock on CPU {}",
            crate::arch::x86_64::percpu::cpu_index()
        );
        loop {
            if let Some(guard) = self.try_lock() {
                return guard;
            }
            if crate::fatal::panicking() {
                if crate::fatal::is_panic_cpu() {
                    // See `crate::fatal`: other CPUs are halted.
                    return unsafe { self.force_lock() };
                }
                loop {
                    crate::arch::x86_64::cpu::cli();
                    crate::arch::x86_64::cpu::hlt();
                }
            }
            #[cfg(feature = "smp")]
            crate::arch::x86_64::tlb::service_pending_if_any();
            core::hint::spin_loop();
        }
    }

    /// Take the lock even if it is held.
    ///
    /// # Safety
    /// Only for the fatal path: interrupts are off and the holder can never
    /// run again, so nothing else can observe the shared access.
    pub unsafe fn force_lock(&self) -> IrqMutexGuard<'_, T> {
        let interrupts_enabled = crate::arch::x86_64::cpu::interrupts_enabled();
        crate::arch::x86_64::cpu::cli();
        self.lock.store(true, Ordering::Release);
        self.owner_cpu
            .store(crate::arch::x86_64::percpu::cpu_index(), Ordering::Release);
        IrqMutexGuard {
            lock: &self.lock,
            owner_cpu: &self.owner_cpu,
            data: unsafe { &mut *self.data.get() },
            interrupts_enabled,
        }
    }
}

impl<'a, T> Deref for IrqMutexGuard<'a, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        self.data
    }
}
impl<'a, T> DerefMut for IrqMutexGuard<'a, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.data
    }
}
impl<'a, T> Drop for IrqMutexGuard<'a, T> {
    fn drop(&mut self) {
        debug_assert!(
            self.owner_cpu.load(Ordering::Acquire) == crate::arch::x86_64::percpu::cpu_index()
                || crate::fatal::panicking(),
            "IrqSpinMutex unlocked by non-owner CPU"
        );
        self.owner_cpu.store(usize::MAX, Ordering::Release);
        self.lock.store(false, Ordering::Release);
        #[cfg(feature = "mm-lock-debug")]
        MM_LOCK_DEPTH.fetch_sub(1, Ordering::AcqRel);
        if self.interrupts_enabled {
            crate::arch::x86_64::cpu::sti();
        }
    }
}

impl<T> SpinMutex<T> {
    pub const fn new(data: T) -> Self {
        Self {
            lock: AtomicBool::new(false),
            data: UnsafeCell::new(data),
        }
    }

    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.lock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| MutexGuard {
                lock: &self.lock,
                data: unsafe { &mut *self.data.get() },
            })
    }

    pub fn lock(&self) -> MutexGuard<'_, T> {
        loop {
            if let Some(guard) = self.try_lock() {
                return guard;
            }
            if crate::fatal::panicking() {
                if crate::fatal::is_panic_cpu() {
                    // See `crate::fatal`: other CPUs are halted.
                    return unsafe { self.force_lock() };
                }
                loop {
                    crate::arch::x86_64::cpu::cli();
                    crate::arch::x86_64::cpu::hlt();
                }
            }
            #[cfg(feature = "smp")]
            crate::arch::x86_64::tlb::service_pending_if_any();
            core::hint::spin_loop();
        }
    }

    /// Take the lock even if it is held.
    ///
    /// # Safety
    /// Only for the fatal path: interrupts are off and the holder can never
    /// run again, so nothing else can observe the shared access.
    pub unsafe fn force_lock(&self) -> MutexGuard<'_, T> {
        self.lock.store(true, Ordering::Release);
        MutexGuard {
            lock: &self.lock,
            data: unsafe { &mut *self.data.get() },
        }
    }

    pub fn is_locked(&self) -> bool {
        self.lock.load(Ordering::Acquire)
    }
}

impl<'a, T> Deref for MutexGuard<'a, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        self.data
    }
}

impl<'a, T> DerefMut for MutexGuard<'a, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.data
    }
}

impl<'a, T> Drop for MutexGuard<'a, T> {
    fn drop(&mut self) {
        debug_assert!(
            self.lock.load(Ordering::Acquire) || crate::fatal::panicking(),
            "SpinMutex unlocked while not held"
        );
        self.lock.store(false, Ordering::Release);
    }
}
