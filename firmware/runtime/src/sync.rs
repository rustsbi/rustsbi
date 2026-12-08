//! Synchronization primitives for M-mode firmware.

use core::{
    cell::UnsafeCell,
    hint::spin_loop,
    ops::{Deref, DerefMut},
    sync::atomic::{AtomicBool, Ordering},
};

pub use spin::Once;

use crate::irq::{self, DisabledLocalIrqGuard};

/// An IRQ-safe spinlock that disables local machine interrupts while held.
///
/// Interrupts are re-enabled between failed acquisition attempts so pending
/// interrupts can be serviced during contention.
pub struct SpinLock<T: ?Sized> {
    locked: AtomicBool,
    data: UnsafeCell<T>,
}

// SAFETY: Access to `T` is mutually excluded across harts by `locked` and
// across local interrupts by `DisabledLocalIrqGuard`.
unsafe impl<T: ?Sized + Send> Send for SpinLock<T> {}
// SAFETY: `SpinLock` provides synchronized interior mutability for `T: Send`.
unsafe impl<T: ?Sized + Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    /// Creates an unlocked spinlock protecting `value`.
    #[inline]
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            data: UnsafeCell::new(value),
        }
    }
}

impl<T: ?Sized> SpinLock<T> {
    /// Disables local interrupts and acquires the lock, spinning until available.
    #[inline]
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        loop {
            if let Some(guard) = self.try_lock() {
                return guard;
            }
            while self.locked.load(Ordering::Relaxed) {
                spin_loop();
            }
        }
    }

    /// Disables local interrupts and attempts to acquire the lock without blocking.
    #[inline]
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        let irq = irq::disable_local();
        if self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            Some(SpinLockGuard { lock: self, irq })
        } else {
            None
        }
    }
}

/// RAII guard for [`SpinLock`].
///
/// Field declaration order ensures `Drop` releases the spinlock before
/// dropping the inner [`DisabledLocalIrqGuard`].
pub struct SpinLockGuard<'a, T: ?Sized> {
    lock: &'a SpinLock<T>,
    irq: DisabledLocalIrqGuard,
}

impl<T: ?Sized> SpinLockGuard<'_, T> {
    /// Returns the local-interrupt exclusion proof held by this lock guard.
    #[inline]
    pub fn irq(&self) -> &DisabledLocalIrqGuard {
        &self.irq
    }
}

impl<T: ?Sized> Deref for SpinLockGuard<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: Holding the lock guarantees exclusive access to `data`.
        unsafe { &*self.lock.data.get() }
    }
}

impl<T: ?Sized> DerefMut for SpinLockGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: Holding the lock guarantees exclusive mutable access to `data`.
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T: ?Sized> Drop for SpinLockGuard<'_, T> {
    #[inline]
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
    }
}
