//! Description of the SOPHGO SG2042 HWMON MCU reset device.

#![forbid(unsafe_code)]

use super::controller;

/// A validated 7-bit I2C slave address.
#[derive(Clone, Copy)]
pub(super) struct I2cAddress(u8);

impl I2cAddress {
    pub(super) fn new(address: usize) -> Option<Self> {
        u8::try_from(address)
            .ok()
            .filter(|address| *address < (1 << 7))
            .map(Self)
    }

    pub(super) const fn get(self) -> u8 {
        self.0
    }
}

/// Validated MCU slave address and parent DesignWare I2C controller registers.
#[derive(Clone, Copy)]
pub(crate) struct Desc {
    pub(super) controller: controller::Desc,
    pub(super) address: I2cAddress,
}
