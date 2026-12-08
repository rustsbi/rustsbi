//! Description of the SOPHGO SG2042 HWMON MCU reset device.

use super::super::I2cAddress;
use super::controller;

/// Validated MCU slave address and parent DesignWare I2C controller registers.
#[derive(Clone, Copy)]
pub(crate) struct Desc {
    pub(super) controller: controller::Desc,
    pub(super) address: I2cAddress,
}
