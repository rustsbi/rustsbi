//! System-reset firmware drivers.

mod pmic_spacemit_p1;
mod sg2042_hwmon_mcu;
mod sifive_test;
mod sunxi_watchdog;
mod syscon;

use alloc::boxed::Box;
use core::time::Duration;
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
    timer,
};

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

    fn from_node(node: FdtNode<'_, '_>) -> Result<Self> {
        if let Some(raw) = crate::devicetree::u32_property(node, "reg") {
            return Self::new(raw as usize).ok_or(Error::InvalidParam);
        }
        let mut entries = node.reg().ok_or(Error::InvalidParam)?;
        let entry = entries.next().ok_or(Error::InvalidParam)?;
        if entries.next().is_some() {
            return Err(Error::InvalidParam);
        }
        Self::new(entry.starting_address as usize).ok_or(Error::InvalidParam)
    }

    const fn get(self) -> u8 {
        self.0
    }
}

const NANOSECONDS_PER_SECOND: u64 = 1_000_000_000;

/// Platform timer frequency used to measure polling timeouts and short delays.
#[derive(Clone, Copy)]
struct Timebase(u64);

impl Timebase {
    fn current() -> Result<Self> {
        let frequency_hz = crate::harts::timebase_frequency_hz().ok_or(Error::InvalidParam)?;
        Ok(Self(u64::from(frequency_hz)))
    }

    fn ticks_for(self, duration: Duration) -> u64 {
        let whole_seconds = duration.as_secs().saturating_mul(self.0);
        let fractional = u64::from(duration.subsec_nanos())
            .saturating_mul(self.0)
            .div_ceil(NANOSECONDS_PER_SECOND);
        whole_seconds.saturating_add(fractional)
    }

    fn delay(self, duration: Duration) -> Result<()> {
        let start = timer::now()?.ok_or(Error::Io)?;
        let ticks = self.ticks_for(duration);
        while timer::now()?.ok_or(Error::Io)?.wrapping_sub(start) < ticks {
            core::hint::spin_loop();
        }
        Ok(())
    }

    fn poll_until<T>(
        self,
        timeout: Duration,
        mut check: impl FnMut() -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let start = timer::now()?.ok_or(Error::Io)?;
        let ticks = self.ticks_for(timeout);
        loop {
            if let Some(value) = check()? {
                return Ok(Some(value));
            }
            if timer::now()?.ok_or(Error::Io)?.wrapping_sub(start) >= ticks {
                return Ok(None);
            }
            core::hint::spin_loop();
        }
    }
}

/// Discovers and initializes the highest-priority reset device in `fdt`.
///
/// An error in a higher-priority candidate stops discovery before fallback.
pub(crate) fn init(fdt: &DeviceTreeView<'_>) -> Result<Option<Box<dyn ResetDevice>>> {
    if let Some(device) = sifive_test::init(fdt)? {
        return Ok(Some(Box::new(device)));
    }
    if let Some(device) = pmic_spacemit_p1::init(fdt)? {
        return Ok(Some(Box::new(device)));
    }
    if let Some(device) = sunxi_watchdog::init_v105(fdt)? {
        return Ok(Some(Box::new(device)));
    }
    if let Some(device) = sunxi_watchdog::init_v104(fdt)? {
        return Ok(Some(Box::new(device)));
    }
    if let Some(device) = sg2042_hwmon_mcu::init(fdt)? {
        return Ok(Some(Box::new(device)));
    }
    Ok(syscon::init(fdt)?.map(|device| Box::new(device) as Box<dyn ResetDevice>))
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
    /// Returns [`runtime::Error::InvalidParam`] if this device cannot represent the
    /// request, or [`runtime::Error::Io`] if the reset operation fails.
    /// A successful reset does not return, so `Ok` is uninhabited.
    fn system_reset(&mut self, request: ResetRequest) -> Result<!>;
}
