//! Sophgo SG2042 platform hooks.

#![forbid(unsafe_code)]

use alloc::vec::Vec;
use runtime::{
    PlatformView, Result, memory::MemoryRegistry, pmp::PmpNapotRegion,
    soc::sophgo::sg2042::SophgoSg2042Soc,
};

use crate::{
    driver::{device::interrupts as interrupt_drivers, platform::Board},
    sbi::{pmu::SbiPmu, vendor::VendorDevices},
};

impl Board for SophgoSg2042Soc {
    fn pmp_deny_regions(
        &self,
        interrupts: &interrupt_drivers::Selection,
    ) -> Result<Vec<PmpNapotRegion>> {
        let (mswi, mtimers) = interrupts.aclint_mmio_windows()?;
        Ok(self.aclint_pmp_deny_regions(mswi, &mtimers)?.to_vec())
    }

    fn init(
        &mut self,
        _platform: &PlatformView<'_>,
        _memory: &mut MemoryRegistry,
        _pmu: &mut Option<SbiPmu>,
    ) -> Result<Option<VendorDevices>> {
        Ok(None)
    }
}
