//! Synchronization primitives for M-mode firmware.

use core::{
    cell::UnsafeCell,
    hint::spin_loop,
    ops::{Deref, DerefMut},
    sync::atomic::{AtomicBool, Ordering},
};

use crate::{
    Error, Result,
    irq::{self, DisabledLocalIrqGuard},
};

/// A thread-safe cell that can be written at most once.
pub struct Once<T>(spin::Once<T>);

impl<T> Once<T> {
    /// Creates an uninitialized cell.
    pub const fn new() -> Self {
        Self(spin::Once::new())
    }

    /// Initializes the cell once with `value`, returning [`Error::AlreadyAvailable`]
    /// if it has already been initialized.
    pub fn init(&self, value: T) -> Result<&T> {
        let mut initialized = false;
        let stored = self.0.call_once(|| {
            initialized = true;
            value
        });
        initialized.then_some(stored).ok_or(Error::AlreadyAvailable)
    }

    /// Initializes the cell once by evaluating `f`, returning [`Error::AlreadyAvailable`]
    /// if it has already been initialized.
    pub fn try_init_with(&self, f: impl FnOnce() -> Result<T>) -> Result<&T> {
        let mut initialized = false;
        let stored = self.0.try_call_once(|| {
            let value = f()?;
            initialized = true;
            Ok(value)
        })?;
        initialized.then_some(stored).ok_or(Error::AlreadyAvailable)
    }

    /// Initializes the cell if empty using `f`, then returns a shared reference.
    pub fn call_once(&self, f: impl FnOnce() -> T) -> &T {
        self.0.call_once(f)
    }

    /// Initializes the cell if empty using a fallible `f`, then returns a shared reference.
    pub fn try_call_once<E>(&self, f: impl FnOnce() -> Result<T, E>) -> Result<&T, E> {
        self.0.try_call_once(f)
    }

    /// Returns a shared reference to the stored value if initialized.
    #[inline]
    pub fn get(&self) -> Option<&T> {
        self.0.get()
    }
}

impl<T> Default for Once<T> {
    fn default() -> Self {
        Self::new()
    }
}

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
