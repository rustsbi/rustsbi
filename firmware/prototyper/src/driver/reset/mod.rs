//! System-reset firmware drivers.
//!
//! Discovery selects one supported reset description without acquiring MMIO.
//! Initialization then creates the selected [`ResetDevice`].

mod pmic_spacemit_p1;
mod sg2042_hwmon_mcu;
mod sifive_test;
mod sunxi_watchdog;
mod syscon;

use alloc::boxed::Box;
use core::time::Duration;
use runtime::{Error, Result, boot::DeviceTreeView, timer};

use crate::devicetree::find_unique;

use pmic_spacemit_p1::P1Pmic;
use sg2042_hwmon_mcu::Sg2042HwmonMcu;
use sifive_test::SifiveTestDevice;
use sunxi_watchdog::{v104::V104Watchdog, v105::V105Watchdog};
use syscon::SysconReset;

const NANOSECONDS_PER_SECOND: u64 = 1_000_000_000;

/// A validated 7-bit I2C slave address shared by I2C-attached reset drivers.
#[derive(Clone, Copy)]
struct I2cAddress(u8);

impl I2cAddress {
    fn new(address: usize) -> Option<Self> {
        u8::try_from(address)
            .ok()
            .filter(|address| *address < (1 << 7))
            .map(Self)
    }

    const fn get(self) -> u8 {
        self.0
    }
}

/// Platform timer frequency used to measure polling timeouts and short delays.
#[derive(Clone, Copy)]
struct Timebase(u64);

impl Timebase {
    fn new(frequency_hz: u32) -> Option<Self> {
        (frequency_hz != 0).then_some(Self(u64::from(frequency_hz)))
    }

    fn ticks_for(self, duration: Duration) -> u64 {
        let whole_seconds = duration.as_secs().saturating_mul(self.0);
        let fractional = u64::from(duration.subsec_nanos())
            .saturating_mul(self.0)
            .div_ceil(NANOSECONDS_PER_SECOND);
        whole_seconds.saturating_add(fractional)
    }

    fn elapsed(self, start: u64, duration: Duration) -> Result<bool> {
        let now = timer::now()?.ok_or(Error::IoError)?;
        Ok(now.wrapping_sub(start) >= self.ticks_for(duration))
    }

    fn delay(self, duration: Duration) -> Result<()> {
        let start = timer::now()?.ok_or(Error::IoError)?;
        while !self.elapsed(start, duration)? {
            core::hint::spin_loop();
        }
        Ok(())
    }
}

/// Parks the calling hart in WFI after issuing an asynchronous reset or poweroff.
fn halt_after_reset() -> ! {
    loop {
        runtime::hart::wait_for_interrupt();
    }
}

/// A selected reset description whose MMIO windows have not been acquired.
pub(crate) enum Desc {
    SifiveTest(sifive_test::Desc),
    SpacemitP1(pmic_spacemit_p1::Desc),
    SunxiV105(sunxi_watchdog::v105::Desc),
    SunxiV104(sunxi_watchdog::v104::Desc),
    Sg2042HwmonMcu(sg2042_hwmon_mcu::Desc),
    Syscon(syscon::Desc),
}

impl Desc {
    /// Acquires MMIO and initializes the selected reset device.
    pub(crate) fn init(self) -> Result<Box<dyn ResetDevice>> {
        let device: Box<dyn ResetDevice> = match self {
            Self::SifiveTest(desc) => Box::new(SifiveTestDevice::init(desc)?),
            Self::SpacemitP1(desc) => Box::new(P1Pmic::init(desc)?),
            Self::SunxiV105(desc) => Box::new(V105Watchdog::init(desc)?),
            Self::SunxiV104(desc) => Box::new(V104Watchdog::init(desc)?),
            Self::Sg2042HwmonMcu(desc) => Box::new(Sg2042HwmonMcu::init(desc)?),
            Self::Syscon(desc) => Box::new(SysconReset::init(desc)?),
        };
        Ok(device)
    }
}

/// Selects the highest-priority reset description without acquiring MMIO.
///
/// An error in a higher-priority candidate stops discovery before fallback.
pub(crate) fn describe(
    fdt: &DeviceTreeView<'_>,
    timebase_frequency_hz: Option<u32>,
) -> Result<Option<Desc>> {
    if let Some(desc) = find_unique(fdt, |node, _| sifive_test::describe(fdt, node))? {
        return Ok(Some(Desc::SifiveTest(desc)));
    }
    if let Some(desc) = find_unique(fdt, |node, parent| {
        pmic_spacemit_p1::describe(fdt, node, parent, timebase_frequency_hz)
    })? {
        return Ok(Some(Desc::SpacemitP1(desc)));
    }
    if let Some(desc) = sunxi_watchdog::v105::describe(fdt)? {
        return Ok(Some(Desc::SunxiV105(desc)));
    }
    if let Some(desc) = find_unique(fdt, |node, _| {
        sunxi_watchdog::v104::describe(fdt, node, timebase_frequency_hz)
    })? {
        return Ok(Some(Desc::SunxiV104(desc)));
    }
    if let Some(desc) = find_unique(fdt, |node, parent| {
        sg2042_hwmon_mcu::describe(fdt, node, parent, timebase_frequency_hz)
    })? {
        return Ok(Some(Desc::Sg2042HwmonMcu(desc)));
    }
    Ok(syscon::describe(fdt)?.map(Desc::Syscon))
}

/// A supported system-reset type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetType {
    /// A request to power off the system.
    Shutdown,
    /// A request to perform a cold reboot.
    ColdReboot,
    /// A request to perform a warm reboot.
    WarmReboot,
    /// A vendor- or platform-specific reset type.
    VendorSpecific(u32),
}

/// The reason supplied with a system-reset request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetReason {
    /// No specific reason.
    NoReason,
    /// A system failure.
    SystemFailure,
    /// An SBI implementation-specific reason.
    SbiSpecific(u32),
    /// A vendor- or platform-specific reason.
    VendorSpecific(u32),
}

/// A validated system-reset request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResetRequest {
    pub(crate) reset_type: ResetType,
    pub(crate) reset_reason: ResetReason,
}

/// A platform system-reset device.
pub(crate) trait ResetDevice: Send {
    /// Attempts the requested reset.
    ///
    /// Returns [`runtime::Error::InvalidArgs`] if this device cannot represent the
    /// request, or [`runtime::Error::IoError`] if the reset operation fails.
    /// A successful reset does not return, so `Ok` is uninhabited.
    fn system_reset(&mut self, request: ResetRequest) -> Result<!>;
}
