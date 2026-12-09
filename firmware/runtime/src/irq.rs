//! Local machine-interrupt exclusion via nesting-counted RAII guards.

use core::{cell::Cell, marker::PhantomData};
use csr::{Clear, Set, Write, standard::isa::privileged::machine::Mstatus};

struct IrqNesting {
    depth: Cell<usize>,
    saved_mie: Cell<bool>,
}

impl IrqNesting {
    const fn new() -> Self {
        Self {
            depth: Cell::new(0),
            saved_mie: Cell::new(false),
        }
    }
}

crate::hart::local::hart_local! {
    static IRQ_NESTING: IrqNesting = IrqNesting::new();
}

/// Proof that local machine interrupts remain disabled for the guard's lifetime.
///
/// Guards may be dropped in any order on the owning hart: interrupts are
/// re-enabled only when the outermost nesting guard on this hart drops and
/// interrupts were previously enabled.
#[must_use = "dropping the guard immediately re-enables local interrupts"]
pub struct DisabledLocalIrqGuard {
    counted: bool,
    saved_mie: bool,
    _not_send_sync: PhantomData<*mut ()>,
}

impl !Send for DisabledLocalIrqGuard {}
impl !Sync for DisabledLocalIrqGuard {}

/// Disables local machine interrupts and returns a guard restoring them on drop.
#[inline]
pub fn disable_local() -> DisabledLocalIrqGuard {
    if crate::hart::local::is_ready() {
        // SAFETY: `tp` is initialized. If `depth > 0`, an outer guard already keeps `MIE == 0`
        // on this hart, so incrementing `depth` needs no CSR write. If `depth == 0`, an
        // interrupting handler restores `depth` to 0 before returning, so clearing `MIE` below
        // establishes exclusion cleanly.
        let nesting = unsafe { IRQ_NESTING.current_unchecked() };
        let depth = nesting.depth.get();
        if depth > 0 {
            nesting.depth.set(depth + 1);
            return DisabledLocalIrqGuard {
                counted: true,
                saved_mie: false,
                _not_send_sync: PhantomData,
            };
        }
        // SAFETY: Clearing MIE atomically preserves all other status bits.
        let was_enabled = unsafe { Mstatus::write(Clear(Mstatus::MIE)) }.get(Mstatus::MIE);
        nesting.saved_mie.set(was_enabled);
        nesting.depth.set(1);
        DisabledLocalIrqGuard {
            counted: true,
            saved_mie: false,
            _not_send_sync: PhantomData,
        }
    } else {
        // SAFETY: Clearing MIE atomically preserves all other status bits.
        let was_enabled = unsafe { Mstatus::write(Clear(Mstatus::MIE)) }.get(Mstatus::MIE);
        DisabledLocalIrqGuard {
            counted: false,
            saved_mie: was_enabled,
            _not_send_sync: PhantomData,
        }
    }
}

/// Disables local machine interrupts and halts the current hart forever.
#[cold]
pub fn disable_local_and_halt() -> ! {
    // SAFETY: Clearing MIE masks local interrupts permanently before halting.
    let _ = unsafe { Mstatus::write(Clear(Mstatus::MIE)) };
    loop {
        crate::instruction::wait_for_interrupt();
    }
}

impl DisabledLocalIrqGuard {
    /// Records interrupt exclusion already established by hardware trap entry or boot.
    ///
    /// # Safety
    ///
    /// `mstatus.MIE` must already be clear on this hart for the guard's lifetime.
    #[inline]
    pub(crate) unsafe fn assume_disabled() -> Self {
        if crate::hart::local::is_ready() {
            // SAFETY: `tp` is initialized and the caller guarantees `MIE == 0`.
            let nesting = unsafe { IRQ_NESTING.current_unchecked() };
            let depth = nesting.depth.get();
            if depth == 0 {
                nesting.saved_mie.set(false);
            }
            nesting.depth.set(depth + 1);
            Self {
                counted: true,
                saved_mie: false,
                _not_send_sync: PhantomData,
            }
        } else {
            Self {
                counted: false,
                saved_mie: false,
                _not_send_sync: PhantomData,
            }
        }
    }
}

impl Drop for DisabledLocalIrqGuard {
    #[inline]
    fn drop(&mut self) {
        if self.counted {
            // SAFETY: `counted` is set only after `tp` is initialized and while `MIE == 0`.
            let nesting = unsafe { IRQ_NESTING.current_unchecked() };
            let depth = nesting.depth.get();
            debug_assert!(depth > 0, "IRQ nesting depth underflow");
            let next = depth - 1;
            nesting.depth.set(next);
            if next == 0 && nesting.saved_mie.replace(false) {
                // SAFETY: The outermost guard is ending on the owning hart.
                unsafe { Mstatus::write(Set(Mstatus::MIE)) };
            }
        } else if self.saved_mie {
            // SAFETY: Early single-hart scope masked MIE and is ending now.
            unsafe { Mstatus::write(Set(Mstatus::MIE)) };
        }
    }
}

/// Resets this hart's IRQ nesting depth before a non-returning transition
/// (such as `mret` or parking) that abandons active Rust call frames.
///
/// # Safety
///
/// Call only with `mstatus.MIE` clear right before abandoning the current
/// M-mode execution frame without running outstanding destructors.
#[inline]
pub(crate) unsafe fn reset_nesting() {
    if crate::hart::local::is_ready() {
        // SAFETY: `tp` is initialized and `MIE == 0`.
        let nesting = unsafe { IRQ_NESTING.current_unchecked() };
        nesting.depth.set(0);
        nesting.saved_mie.set(false);
    }
}
