#![forbid(unsafe_code)]

//! Board selection and shared platform initialization.
//!
//! The boot hart reads the device tree and publishes the initialized services.

pub(crate) mod allwinner;
mod boot;
mod harts;
mod interrupts;
mod report;
mod sophgo_sg2042;
pub(crate) mod spacemit_k1;

pub(crate) mod qemu_aplic;

use alloc::{boxed::Box, vec::Vec};
use core::sync::atomic::{AtomicBool, Ordering};

use runtime::{
    PlatformView, Result, memory::MemoryRegistry, pmp::PmpNapotRegion,
    soc::sophgo::sg2042::SophgoSg2042Soc,
};

use crate::{
    driver::device::interrupts as interrupt_drivers,
    sbi::{pmu::PmuOverflowControl, vendor::VendorDevices},
};

pub(crate) use boot::init;
pub use boot::wait_until_ready;
pub(crate) use interrupts::TimerDesc;
pub(crate) use spacemit_k1::secondary_soc;

static TRAP_TLB_FLUSH: AtomicBool = AtomicBool::new(false);

/// Records platform-wide Runtime trap workarounds from the recognized SoC.
pub(crate) fn configure_trap_workarounds(platform: &PlatformView<'_>) -> Result<()> {
    TRAP_TLB_FLUSH.store(
        platform.soc::<SophgoSg2042Soc>()?.is_some(),
        Ordering::Release,
    );
    Ok(())
}

/// Returns whether this platform requires flushing TLB entries on trap entry.
pub(crate) fn needs_trap_tlb_flush() -> bool {
    TRAP_TLB_FLUSH.load(Ordering::Acquire)
}

/// Board-specific startup operations performed on the boot hart.
pub(crate) trait Board {
    /// Returns any platform-specific M-mode-only PMP deny regions.
    fn pmp_deny_regions(
        &self,
        _interrupts: &interrupt_drivers::Selection,
    ) -> Result<Vec<PmpNapotRegion>> {
        Ok(Vec::new())
    }

    fn pmu_overflow_control(&self) -> Option<Box<dyn PmuOverflowControl>> {
        None
    }

    /// Prepares hardware before console and interrupt devices are bound.
    ///
    /// Returns the offset to a second mapping of firmware memory if PMP must protect it.
    fn early_init(
        &mut self,
        _memory: &mut MemoryRegistry,
        _timer: Option<&TimerDesc>,
    ) -> Result<Option<u64>> {
        Ok(None)
    }

    /// Initializes board devices after the shared devices are ready and returns
    /// any hardware used by vendor SBI extensions.
    fn init(
        &mut self,
        _platform: &PlatformView<'_>,
        _memory: &mut MemoryRegistry,
    ) -> Result<Option<VendorDevices>> {
        Ok(None)
    }
}

pub(crate) struct Generic;

impl Board for Generic {}
