//! Synopsys DesignWare APB I2C controller transport.

#![forbid(unsafe_code)]

mod description;
mod device;

pub(super) use description::Desc;
pub(super) use device::DwI2cController;
