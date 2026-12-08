//! SOPHGO SG2042 hardware-monitoring MCU reset execution.

use runtime::{Error, Result};

use super::super::{
    I2cAddress, ResetDevice, ResetReason, ResetRequest, ResetType, halt_after_reset,
};
use super::controller::DwI2cController;
use super::description::Desc;

const SG2042_BOARD_TYPE_MASK: u8 = 0x80;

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
pub(in super::super) struct Sg2042HwmonMcu {
    i2c: DwI2cController,
    address: I2cAddress,
}

impl Sg2042HwmonMcu {
    pub(in super::super) fn init(description: Desc) -> Result<Self> {
        let Desc {
            controller,
            address,
        } = description;
        let i2c = DwI2cController::init(controller)?;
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
        Ok(Self { i2c, address })
    }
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
        halt_after_reset()
    }
}
