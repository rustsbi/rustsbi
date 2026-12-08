//! Description of the SpacemiT P1 PMIC reset.

use super::super::I2cAddress;
use super::controller;

/// A validated PMIC address and the registers of its parent I2C controller.
///
/// The controller's MMIO region has not been acquired yet.
#[derive(Clone, Copy)]
pub(crate) struct Desc {
    pub(super) controller: controller::Desc,
    pub(super) address: I2cAddress,
}
