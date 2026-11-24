//! Sophgo SG2042 platform hooks.

#![forbid(unsafe_code)]

use alloc::{boxed::Box, vec::Vec};
use runtime::{
    PlatformView, Result, memory::MemoryRegistry, pmp::PmpNapotRegion, pmu::HardwareCounter,
    soc::sophgo::sg2042::SophgoSg2042Soc,
};

use crate::{
    driver::{device::interrupts as interrupt_drivers, platform::Board},
    sbi::{
        pmu::{PmuOverflowControl, SbiPmu},
        vendor::VendorDevices,
    },
};

impl PmuOverflowControl for SophgoSg2042Soc {
    fn reset_all(&self) {
        self.reset_pmu_overflow_state();
    }

    fn prepare_start(&self, counter: HardwareCounter) {
        self.enable_pmu_counter_overflow(counter);
    }

    fn disable_interrupt(&self, counter: HardwareCounter) {
        self.disable_pmu_counter_overflow(counter);
    }
}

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
        pmu: &mut Option<SbiPmu>,
    ) -> Result<Option<VendorDevices>> {
        let configured = pmu
            .take()
            .unwrap_or_default()
            .with_overflow_control(Box::new(*self));
        *pmu = Some(configured);
        Ok(None)
    }
}
