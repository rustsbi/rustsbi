//! SOPHGO SG2042 hardware-monitoring MCU reset execution.

#![forbid(unsafe_code)]

use runtime::{
    memory::MemoryRegistry,
    reset::{Error, Result},
};

use super::super::{ResetDevice, ResetReason, ResetRequest, ResetType};
use super::controller::DwI2cController;
use super::description::{Desc, I2cAddress};

const SG2042_BOARD_TYPE_MASK: u8 = 0x80;
const CMD_POWEROFF: u8 = 0x02;
const CMD_REBOOT: u8 = 0x07;

#[repr(u8)]
enum Register {
    BoardType = 0x00,
    Command = 0x03,
}

fn command_for_request(request: ResetRequest) -> Option<u8> {
    match (request.reset_type(), request.reset_reason()) {
        (ResetType::Shutdown, ResetReason::NoReason | ResetReason::SystemFailure) => {
            Some(CMD_POWEROFF)
        }
        (
            ResetType::ColdReboot | ResetType::WarmReboot,
            ResetReason::NoReason | ResetReason::SystemFailure,
        ) => Some(CMD_REBOOT),
        _ => None,
    }
}

/// SG2042 onboard HWMON MCU bound to its parent DesignWare I2C controller.
pub(in super::super) struct Sg2042HwmonMcu {
    i2c: DwI2cController,
    address: I2cAddress,
}

impl Sg2042HwmonMcu {
    pub(in super::super) fn init(
        description: Desc,
        memory: &mut MemoryRegistry,
    ) -> runtime::Result<Self> {
        let Desc {
            controller,
            address,
        } = description;
        let i2c = DwI2cController::init(controller, memory)?;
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

    fn park(&self) -> ! {
        loop {
            runtime::instruction::wait_for_interrupt();
        }
    }
}

impl ResetDevice for Sg2042HwmonMcu {
    fn system_reset(&mut self, request: ResetRequest) -> Result<!> {
        let Some(command) = command_for_request(request) else {
            return Err(Error::InvalidParam);
        };
        if let Err(error) = self
            .i2c
            .write_register(self.address, Register::Command as u8, command)
        {
            error!("SG2042 HWMON MCU: reset transaction failed: {error}");
            return Err(Error::Failed);
        }
        self.park()
    }
}
