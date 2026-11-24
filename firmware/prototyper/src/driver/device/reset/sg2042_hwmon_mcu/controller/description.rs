//! Resource descriptor for the parent DesignWare I2C controller.

#![forbid(unsafe_code)]

use runtime::memory::RegRange;

/// DesignWare I2C MMIO window and platform timebase needed to reach the MCU.
#[derive(Clone, Copy)]
pub(in super::super) struct Desc {
    pub(in super::super) registers: RegRange,
    pub(in super::super) timebase_frequency_hz: Option<u32>,
}
