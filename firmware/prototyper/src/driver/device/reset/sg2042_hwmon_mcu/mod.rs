//! SOPHGO SG2042 hardware-monitoring MCU reset driver.
//!
//! # Shared-Bus Assumption
//!
//! Matching OpenSBI's `fdt_reset_sg2042_hwmon_mcu` model, Prototyper shares
//! the parent DesignWare I2C controller with S-mode rather than hiding its
//! DT node or isolating its MMIO page with PMP. Boot probing and SBI SRST
//! assume platform clock gating keeps the I2C controller clocked and S-mode
//! ceases transfers on that bus during system shutdown or reboot.
//!
//! # References
//!
//! - Firmware implementation: [OpenSBI SG2042 MCU reset](https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/lib/utils/reset/fdt_reset_sg2042_hwmon_mcu.c)
//!   — board-type check, register map, and shutdown/reboot commands.

#![forbid(unsafe_code)]

mod controller;
mod description;
mod device;

use runtime::{Error, FdtNode, PlatformView};

use super::primary_registers;
pub(super) use description::Desc;
use description::I2cAddress;
pub(super) use device::Sg2042HwmonMcu;

const MCU_COMPATIBLES: [&str; 1] = ["sophgo,sg2042-hwmon-mcu"];
const I2C_COMPATIBLES: [&str; 1] = ["snps,designware-i2c"];

/// Describes an SG2042 HWMON MCU and its parent DesignWare I2C controller.
pub(super) fn describe(
    platform: &PlatformView<'_>,
    node: FdtNode<'_, '_>,
    parent: Option<FdtNode<'_, '_>>,
    timebase_frequency_hz: Option<u32>,
) -> runtime::Result<Option<Desc>> {
    let Some(compatibles) = node.compatible() else {
        return Ok(None);
    };
    if !compatibles
        .all()
        .any(|compatible| MCU_COMPATIBLES.contains(&compatible))
    {
        return Ok(None);
    }

    // Child `reg` is an I2C slave address on its parent controller, not MMIO.
    let mut address_entries = node.reg().ok_or(Error::InvalidArgs)?;
    let address_entry = address_entries.next().ok_or(Error::InvalidArgs)?;
    if address_entries.next().is_some() {
        return Err(Error::InvalidArgs);
    }
    let address =
        I2cAddress::new(address_entry.starting_address as usize).ok_or(Error::InvalidArgs)?;

    let parent = parent.ok_or(Error::InvalidArgs)?;
    let parent_compatibles = parent.compatible().ok_or(Error::InvalidArgs)?;
    if !parent_compatibles
        .all()
        .any(|compatible| I2C_COMPATIBLES.contains(&compatible))
    {
        return Err(Error::InvalidArgs);
    }
    let controller = controller::Desc {
        registers: primary_registers(platform, parent)?,
        timebase_frequency_hz,
    };
    Ok(Some(Desc {
        controller,
        address,
    }))
}
