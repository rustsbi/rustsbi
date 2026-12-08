//! Andes M-mode cache-control CSRs (`mcache_ctl`, `mmisc_ctl`, and CCTL).

pub use csr::vendor::andes::CacheLineOperation;

use csr::{
    Read,
    vendor::andes::{self, McacheCtl, MmiscCtl},
};

use crate::{Error, Result, irq, memory::SupervisorRam};

/// Capability handle proving coldboot verified an Andes A27L2 core supporting CCTL CSRs.
#[derive(Clone, Copy)]
pub struct AndesCctl(());

impl AndesCctl {
    /// Physical cache-line size used by Andes A27L2 CCTL maintenance.
    pub const LINE_SIZE: usize = 64;

    #[cfg(target_arch = "riscv32")]
    pub(crate) const fn new() -> Self {
        Self(())
    }

    /// Reads the current hart's Andes `mcache_ctl` CSR.
    pub fn read_mcache_ctl(self) -> usize {
        // SAFETY: Handle construction verified RV32 Andes A27L2 hardware in M-mode.
        unsafe { McacheCtl::read_unchecked() }
    }

    /// Reads the current hart's Andes `mmisc_ctl` CSR.
    pub fn read_mmisc_ctl(self) -> usize {
        // SAFETY: Handle construction verified RV32 Andes A27L2 hardware in M-mode.
        unsafe { MmiscCtl::read_unchecked() }
    }

    /// Applies an L1 CCTL line command to a single validated 64-byte supervisor RAM cache line.
    pub fn maintain_line(self, line: SupervisorRam, operation: CacheLineOperation) -> Result<()> {
        let range = line.range();
        if range.size() != Self::LINE_SIZE || !range.start().is_aligned_to(Self::LINE_SIZE) {
            return Err(Error::InvalidParam);
        }
        let _irq = irq::disable_local();
        // SAFETY: Handle proves M-mode physical CCTL access on verified Andes A27L2,
        // serialized by local IRQ masking and confined to a validated 64-byte line.
        unsafe { andes::maintain_line(range.start().as_usize(), operation) };
        Ok(())
    }

    /// Writes back and invalidates the current hart's entire L1 data cache via CCTL.
    pub fn write_back_and_invalidate_all(self) {
        let _irq = irq::disable_local();
        // SAFETY: Local IRQ exclusion serializes CCTL on verified Andes A27L2 hardware.
        unsafe { andes::write_back_and_invalidate_all() };
    }
}
