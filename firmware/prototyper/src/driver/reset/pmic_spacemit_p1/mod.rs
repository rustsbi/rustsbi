//! SpacemiT P1 PMIC reset driver.
//!
//! # References
//!
//! - Reference implementation: [Linux P1 reboot driver](https://github.com/torvalds/linux/blob/2687c848e57820651b9f69d30c4710f4219f7dbf/drivers/power/reset/spacemit-p1-reboot.c)
//!   — power-control register and reset/shutdown bits used by K1 systems.

mod i2c;

use bitflags::bitflags;
use runtime::{Error, Result, boot::DeviceTreeView, irq};

use super::{I2cAddress, ResetDevice, ResetReason, ResetRequest, ResetType};
use crate::devicetree::{find_unique, is_compatible};
use i2c::K1I2cController;

const PMIC_COMPATIBLES: [&str; 2] = ["spacemit,p1", "ky,spm8821"];
const I2C_COMPATIBLES: [&str; 2] = ["spacemit,k1-i2c", "ky,i2c"];

/// Discovers and initializes the SpacemiT P1 PMIC and its parent I2C controller.
pub(super) fn init(fdt: &DeviceTreeView<'_>) -> Result<Option<P1Pmic>> {
    let Some((registers, address)) = find_unique(fdt, |node, parent| {
        if !is_compatible(node, &PMIC_COMPATIBLES) {
            return Ok(None);
        }
        let address = I2cAddress::from_node(node)?;
        let parent = parent.ok_or(Error::InvalidParam)?;
        if !is_compatible(parent, &I2C_COMPATIBLES) {
            return Err(Error::InvalidParam);
        }
        Ok(Some((fdt.reg(parent)?, address)))
    })?
    else {
        return Ok(None);
    };
    Ok(Some(P1Pmic {
        i2c: K1I2cController::init(registers)?,
        address,
    }))
}

#[repr(u8)]
enum Register {
    PowerControl2 = 0x7e,
}

bitflags! {
    struct PowerControl: u8 {
        const RESET = 1 << 1;
        const SHUTDOWN = 1 << 2;
    }
}

impl PowerControl {
    fn for_request(req: ResetRequest) -> Option<Self> {
        match (req.reset_type, req.reset_reason) {
            (ResetType::Shutdown, ResetReason::NoReason | ResetReason::SystemFailure) => {
                Some(Self::SHUTDOWN)
            }
            (
                ResetType::ColdReboot | ResetType::WarmReboot,
                ResetReason::NoReason | ResetReason::SystemFailure,
            ) => Some(Self::RESET),
            _ => None,
        }
    }
}

/// A P1 PMIC bound to the K1 I2C controller that reaches it.
pub(super) struct P1Pmic {
    i2c: K1I2cController,
    address: I2cAddress,
}

impl P1Pmic {
    fn set_power_control(&self, control: PowerControl) -> Result<()> {
        let register = Register::PowerControl2 as u8;
        let current = self.i2c.read_register(self.address, register)?;
        self.i2c.write_register(
            self.address,
            register,
            (PowerControl::from_bits_retain(current) | control).bits(),
        )
    }
}

impl ResetDevice for P1Pmic {
    fn system_reset(&mut self, request: ResetRequest) -> Result<!> {
        let Some(control) = PowerControl::for_request(request) else {
            return Err(Error::InvalidParam);
        };
        if let Err(error) = self.set_power_control(control) {
            error!("P1 PMIC: power-control transaction failed: {error}");
            return Err(error);
        }
        irq::disable_local_and_halt()
    }
}
