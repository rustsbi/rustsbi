//! SpacemiT P1 PMIC reset driver.
//!
//! # References
//!
//! - Reference implementation: [Linux P1 reboot driver](https://github.com/torvalds/linux/blob/2687c848e57820651b9f69d30c4710f4219f7dbf/drivers/power/reset/spacemit-p1-reboot.c)
//!   — power-control register and reset/shutdown bits used by K1 systems.

mod controller;
mod description;
mod device;

use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
};

use crate::devicetree::{is_compatible, u32_property};

use super::I2cAddress;
pub(super) use description::Desc;
pub(super) use device::P1Pmic;

const PMIC_COMPATIBLES: [&str; 2] = ["spacemit,p1", "ky,spm8821"];
const I2C_COMPATIBLES: [&str; 2] = ["spacemit,k1-i2c", "ky,i2c"];

/// Describes a PMIC and its parent I2C controller without acquiring MMIO.
pub(super) fn describe(
    fdt: &DeviceTreeView<'_>,
    node: FdtNode<'_, '_>,
    parent: Option<FdtNode<'_, '_>>,
    timebase_frequency_hz: Option<u32>,
) -> Result<Option<Desc>> {
    if !is_compatible(node, &PMIC_COMPATIBLES) {
        return Ok(None);
    }

    // The I2C binding encodes the device address in one cell.
    let address = u32_property(node, "reg")
        .and_then(|raw| I2cAddress::new(raw as usize))
        .ok_or(Error::InvalidParam)?;

    let parent = parent.ok_or(Error::InvalidParam)?;
    if !is_compatible(parent, &I2C_COMPATIBLES) {
        return Err(Error::InvalidParam);
    }
    let controller = controller::Desc {
        registers: fdt.reg(parent)?,
        timebase_frequency_hz,
    };
    Ok(Some(Desc {
        controller,
        address,
    }))
}
