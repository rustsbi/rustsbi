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

mod i2c;

use runtime::{Error, Result, boot::DeviceTreeView, irq};

use super::{I2cAddress, ResetDevice, ResetReason, ResetRequest, ResetType};
use crate::devicetree::{find_unique, is_compatible};
use i2c::DwI2cController;

const MCU_COMPATIBLE: &str = "sophgo,sg2042-hwmon-mcu";
const I2C_COMPATIBLE: &str = "snps,designware-i2c";
const SG2042_BOARD_TYPE_MASK: u8 = 0x80;

/// Discovers and initializes the SG2042 HWMON MCU and its parent DesignWare I2C controller.
pub(super) fn init(fdt: &DeviceTreeView<'_>) -> Result<Option<Sg2042HwmonMcu>> {
    let Some((registers, address)) = find_unique(fdt, |node, parent| {
        if !is_compatible(node, &[MCU_COMPATIBLE]) {
            return Ok(None);
        }
        let address = I2cAddress::from_node(node)?;
        let parent = parent.ok_or(Error::InvalidParam)?;
        if !is_compatible(parent, &[I2C_COMPATIBLE]) {
            return Err(Error::InvalidParam);
        }
        Ok(Some((fdt.reg(parent)?, address)))
    })?
    else {
        return Ok(None);
    };
    let i2c = DwI2cController::init(registers)?;
    match i2c.read_register(address, Register::BoardType as u8) {
        Ok(board_type) if board_type & SG2042_BOARD_TYPE_MASK != 0 => {
            info!("SG2042 HWMON MCU: detected board type {board_type:#04x}");
        }
        Ok(board_type) => {
            warn!(
                "SG2042 HWMON MCU: unexpected board type {board_type:#04x}; keeping reset device"
            );
        }
        Err(error) => {
            warn!("SG2042 HWMON MCU: board-type probe failed ({error}); keeping reset device");
        }
    }
    Ok(Some(Sg2042HwmonMcu { i2c, address }))
}

#[repr(u8)]
enum Register {
    BoardType = 0x00,
    Command = 0x03,
}

#[repr(u8)]
#[derive(Clone, Copy)]
enum Command {
    PowerOff = 0x02,
    Reboot = 0x07,
}

impl Command {
    fn for_request(request: ResetRequest) -> Option<Self> {
        match (request.reset_type, request.reset_reason) {
            (ResetType::Shutdown, ResetReason::NoReason | ResetReason::SystemFailure) => {
                Some(Self::PowerOff)
            }
            (
                ResetType::ColdReboot | ResetType::WarmReboot,
                ResetReason::NoReason | ResetReason::SystemFailure,
            ) => Some(Self::Reboot),
            _ => None,
        }
    }
}

/// SG2042 onboard HWMON MCU bound to its parent DesignWare I2C controller.
pub(super) struct Sg2042HwmonMcu {
    i2c: DwI2cController,
    address: I2cAddress,
}

impl ResetDevice for Sg2042HwmonMcu {
    fn system_reset(&mut self, request: ResetRequest) -> Result<!> {
        let Some(command) = Command::for_request(request) else {
            return Err(Error::InvalidParam);
        };
        if let Err(error) =
            self.i2c
                .write_register(self.address, Register::Command as u8, command as u8)
        {
            error!("SG2042 HWMON MCU: reset transaction failed: {error}");
            return Err(error);
        }
        irq::disable_local_and_halt()
    }
}
