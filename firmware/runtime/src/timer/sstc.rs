//! Current-hart supervisor timer comparison registers.

use core::sync::atomic::{AtomicU8, Ordering};
use csr::{
    Read, Set, Write,
    standard::isa::privileged::{machine::Menvcfg, supervisor::Stimecmp},
};

use crate::{
    hart::{hart_local, local},
    irq::DisabledLocalIrqGuard,
};

const UNKNOWN: u8 = 0;
const ABSENT: u8 = 1;
const PRESENT: u8 = 2;

hart_local! {
    // Only the owning hart accesses this probe result. No other data is published.
    static SUPPORT: AtomicU8 = AtomicU8::new(UNKNOWN);
}

/// Supervisor comparison registers detected on the current hart.
#[derive(Clone, Copy)]
pub(super) struct Sstc(());

impl Sstc {
    pub(super) fn detect(_irq: &DisabledLocalIrqGuard) -> Option<Self> {
        let support = SUPPORT.current();
        let state = match support.load(Ordering::Relaxed) {
            UNKNOWN => {
                // SAFETY: `.ex_table` handles absent `stimecmp` with local IRQs disabled.
                let found = unsafe { Stimecmp::try_read() }.is_ok();
                let state = if found { PRESENT } else { ABSENT };
                support.store(state, Ordering::Relaxed);
                state
            }
            state => state,
        };
        (state == PRESENT).then_some(Self(()))
    }

    #[inline]
    pub(super) fn current() -> Option<Self> {
        (local::is_ready() && SUPPORT.current().load(Ordering::Relaxed) == PRESENT)
            .then_some(Self(()))
    }

    /// Sets `menvcfg.STCE` on this hart.
    pub(super) fn enable_supervisor_access(&self, _irq: &DisabledLocalIrqGuard) {
        // SAFETY: Sstc was detected on this hart and local interrupts are disabled.
        unsafe { Menvcfg::write(Set(Menvcfg::STCE)) };
    }

    /// Replaces the current hart's absolute supervisor deadline.
    #[inline]
    pub(super) fn set_deadline(&self, deadline: u64) {
        // RV64 writes stimecmp in one instruction, so local IRQs can stay enabled.
        #[cfg(not(target_arch = "riscv64"))]
        let _irq = crate::irq::disable_local();
        // SAFETY: M-mode probing verified the comparator CSR(s) on this hart.
        unsafe { Stimecmp::write(deadline) };
    }
}
