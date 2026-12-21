//! Platform-side register access for the SBI CPPC service.

use runtime::{Result, hart::HartId};

/// Operations the SBI CPPC service needs from a platform backend.
pub(crate) trait CppcBackend: Send + Sync {
    /// Returns the implemented register width, or `None` when the register is absent.
    fn probe(&self, hart: HartId, reg_id: u32) -> Result<Option<u32>>;

    /// Reads the full value. The SBI adapter applies the probed width and XLEN.
    fn read(&self, hart: HartId, reg_id: u32) -> Result<u64>;

    /// Writes a register after the SBI adapter has checked support and access.
    fn write(&self, hart: HartId, reg_id: u32, value: u64) -> Result<()>;
}
