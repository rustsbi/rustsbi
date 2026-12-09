//! T-Head PLIC access delegation to the supervisor.

use core::mem::size_of;
use runtime::{
    Result,
    memory::{MmioRegion, RegRange},
};

/// Compatible strings for the T-Head PLIC variants.
pub(super) const COMPATIBLES: [&str; 2] = ["thead,c900-plic", "allwinner,thead,c900-plic"];

const CONTROL_OFFSET: usize = 0x1f_fffc;
const SUPERVISOR_ACCESS_ENABLE: u32 = 1;

/// Delegates T-Head PLIC register access to the supervisor.
pub(super) fn enable_supervisor_access(registers: RegRange) -> Result<()> {
    let control = MmioRegion::acquire(registers.subrange(CONTROL_OFFSET, size_of::<u32>())?)?;
    control.write(0, SUPERVISOR_ACCESS_ENABLE.to_le())
}
