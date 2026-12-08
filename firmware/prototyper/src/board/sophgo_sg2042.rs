//! Sophgo SG2042 board setup: ACLINT PMP isolation, C9xx TLB erratum, and PMU overflow control.

use alloc::vec::Vec;
use runtime::{
    Error, Result,
    boot::DeviceTreeView,
    memory::{PhysAddr, PhysAddrRange},
    soc::sophgo::SophgoSg2042Soc,
};

use super::Board;
use crate::{driver::aclint, sbi::vendor::Vendor};

const MSWI_REGION_BASE: u64 = 0x70_9400_0000;
const MSWI_REGION_SIZE: usize = 0x4000;
const MTIMER_REGION_BASE: u64 = 0x70_ac00_0000;
const MTIMER_REGION_SIZE: usize = 0x10_0000;

/// Sophgo SG2042 board hooks backed by Runtime's SG2042 SoC capability.
pub(super) struct SophgoSg2042(SophgoSg2042Soc);

impl SophgoSg2042 {
    pub(super) const fn new(soc: SophgoSg2042Soc) -> Self {
        Self(soc)
    }
}

impl Board for SophgoSg2042 {
    fn init(
        &self,
        fdt: &DeviceTreeView<'_>,
        pmp_deny: &mut Vec<PhysAddrRange>,
    ) -> Result<Option<Vendor>> {
        self.0.install_tlb_erratum()?;
        self.0.install_pmu_overflow_control()?;
        let (mswi, mtimers) = aclint::collect_ranges(fdt)?;
        pmp_deny.extend(aclint_pmp_deny_ranges(mswi, &mtimers)?);
        Ok(None)
    }

    fn warm_init(&self) -> Result<()> {
        self.0.install_tlb_erratum()
    }
}

/// Validates that discovered ACLINT ranges lie inside SG2042's fixed MSWI/MTIMER windows.
fn aclint_pmp_deny_ranges(
    mswi: Option<PhysAddrRange>,
    mtimers: &[PhysAddrRange],
) -> Result<[PhysAddrRange; 2]> {
    let mswi_region =
        PhysAddrRange::from_start_len(PhysAddr::try_from(MSWI_REGION_BASE)?, MSWI_REGION_SIZE)?;
    let mtimer_region =
        PhysAddrRange::from_start_len(PhysAddr::try_from(MTIMER_REGION_BASE)?, MTIMER_REGION_SIZE)?;

    let mswi_outside = mswi.is_some_and(|range| !mswi_region.contains(range));
    let mtimer_outside = mtimers.iter().any(|&range| !mtimer_region.contains(range));
    if mswi_outside || mtimer_outside {
        return Err(Error::InvalidParam);
    }
    Ok([mswi_region, mtimer_region])
}
