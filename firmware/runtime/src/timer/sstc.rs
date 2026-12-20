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

const PRESENT: u8 = 0;
const ABSENT: u8 = 1;
const UNKNOWN: u8 = 2;

hart_local! {
    // Only the owning hart accesses this byte. No other data is published.
    static SSTC: AtomicU8 = AtomicU8::new(UNKNOWN);
}

/// Supervisor comparison registers detected on the current hart.
#[derive(Clone, Copy)]
pub(super) struct Sstc(());

impl Sstc {
    #[inline]
    pub(super) fn current() -> Option<Self> {
        (local::is_ready() && SSTC.current().load(Ordering::Relaxed) == PRESENT).then_some(Self(()))
    }

    /// Probe once per hart and restore supervisor access on warm boots.
    pub(super) fn init_hart(_irq: &DisabledLocalIrqGuard) {
        let state = SSTC.current();
        match state.load(Ordering::Relaxed) {
            ABSENT => return,
            PRESENT => {}
            _ => {
                // SAFETY: `.ex_table` handles absent `stimecmp` with local IRQs disabled.
                if unsafe { Stimecmp::try_read() }.is_err() {
                    state.store(ABSENT, Ordering::Relaxed);
                    return;
                }
            }
        }
        // SAFETY: Sstc was detected on this hart and local interrupts are disabled.
        unsafe { Menvcfg::write(Set(Menvcfg::STCE)) };
        state.store(PRESENT, Ordering::Relaxed);
    }

    /// Replaces the current hart's absolute supervisor deadline.
    #[inline(always)]
    pub(super) fn set_deadline(&self, deadline: u64) {
        // RV64 writes stimecmp in one instruction, so local IRQs can stay enabled.
        #[cfg(not(target_arch = "riscv64"))]
        let _irq = crate::irq::disable_local();
        // SAFETY: M-mode probing verified the comparator CSR(s) on this hart.
        unsafe { Stimecmp::write(deadline) };
    }
}
