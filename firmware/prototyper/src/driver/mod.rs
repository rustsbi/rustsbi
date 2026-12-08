//! Drivers for devices shared by multiple platforms.

pub(crate) mod aclint;
pub(crate) mod cci;
pub(crate) mod clint;
pub(crate) mod console;
mod hart_slot;
pub(crate) mod imsic;
pub(crate) mod mswi;
pub(crate) mod mtimer;
pub(crate) mod plicsw;
pub(crate) mod plmt;
pub(crate) mod qemu_aplic;
pub(crate) mod reset;
pub(crate) mod thead_plic;
