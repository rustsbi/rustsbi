//! Current-hart supervisor timer comparison registers.

use csr::{
    Read, Set, Write,
    standard::isa::privileged::{machine::Menvcfg, supervisor::Stimecmp},
};

use crate::irq::DisabledLocalIrqGuard;

/// Supervisor comparison registers detected on the current hart.
#[derive(Clone, Copy)]
pub(super) struct Sstc(());

impl Sstc {
    pub(super) fn detect(_irq: &DisabledLocalIrqGuard) -> Option<Self> {
        // SAFETY: `.ex_table` handles absent `stimecmp` with local IRQs disabled.
        unsafe { Stimecmp::try_read() }.ok().map(|_| Self(()))
    }

    /// Sets `menvcfg.STCE` on this hart.
    pub(super) fn enable_supervisor_access(&self, _irq: &DisabledLocalIrqGuard) {
        // SAFETY: Sstc was detected on this hart and local interrupts are disabled.
        unsafe { Menvcfg::write(Set(Menvcfg::STCE)) };
    }

    /// Replaces the current hart's absolute supervisor deadline.
    pub(super) fn set_deadline(&self, deadline: u64) {
        // RV64 writes stimecmp in one instruction, so local IRQs can stay enabled.
        #[cfg(not(target_arch = "riscv64"))]
        let _irq = crate::irq::disable_local();
        // SAFETY: M-mode probing verified the comparator CSR(s) on this hart.
        unsafe { Stimecmp::write(deadline) };
    }
}
