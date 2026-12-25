//! Drivers for devices shared by multiple platforms.

#![forbid(unsafe_code)]

pub(crate) mod cci;
pub(crate) mod console;
pub(crate) mod core_devices;
pub(crate) mod reset;
