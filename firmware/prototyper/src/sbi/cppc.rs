//! Collaborative Processor Performance Control.
//!
//! # References
//!
//! - Specification: [RISC-V SBI CPPC extension](https://docs.riscv.org/reference/sbi/v3.0/ext-cppc.html) —
//!   register discovery and access operations.

use alloc::boxed::Box;
use runtime::{
    Error, Result,
    hart::{HartId, Xlen},
    rustsbi::{Cppc, SbiRet},
};
use sbi_spec::cppc::register;

use crate::driver::cppc::CppcBackend;

/// SBI CPPC service over the platform's selected register backend.
pub(super) struct SbiCppc {
    backend: Box<dyn CppcBackend>,
}

impl SbiCppc {
    pub(super) fn new(backend: Box<dyn CppcBackend>) -> Self {
        Self { backend }
    }

    const fn is_reserved_reg(reg_id: u32) -> bool {
        const LAST_ACPI_REGISTER: u32 = register::NOMINAL_FREQUENCY;
        !matches!(
            reg_id,
            0..=LAST_ACPI_REGISTER | register::TRANSITION_LATENCY
        )
    }

    const fn is_read_only_reg(reg_id: u32) -> bool {
        matches!(
            reg_id,
            register::HIGHEST_PERFORMANCE..=register::GUARANTEED_PERFORMANCE
                | register::COUNTER_WRAP_TIME..=register::DELIVERED_COUNTER
                | register::REFERENCE_PERFORMANCE..=register::NOMINAL_FREQUENCY
                | register::TRANSITION_LATENCY
        )
    }

    // Only the three counter-related registers can be wider than 32 bits.
    fn probe_width(&self, hart: HartId, reg_id: u32) -> Result<Option<u32>> {
        match self.backend.probe(hart, reg_id)? {
            width @ (None | Some(32)) => Ok(width),
            Some(0) => Err(Error::Failed),
            Some(64)
                if matches!(
                    reg_id,
                    register::COUNTER_WRAP_TIME..=register::DELIVERED_COUNTER
                ) =>
            {
                Ok(Some(64))
            }
            Some(_) => Err(Error::Failed),
        }
    }

    fn map_backend_error(error: Error) -> SbiRet {
        match error {
            Error::NotSupported => SbiRet::not_supported(),
            _ => SbiRet::failed(),
        }
    }
}

impl Cppc for SbiCppc {
    fn probe(&self, reg_id: u32) -> SbiRet {
        if Self::is_reserved_reg(reg_id) {
            return SbiRet::invalid_param();
        }
        match self.probe_width(HartId::current(), reg_id) {
            Ok(width) => SbiRet::success(width.unwrap_or(0) as usize),
            Err(_) => SbiRet::failed(),
        }
    }

    fn read(&self, reg_id: u32) -> SbiRet {
        if Self::is_reserved_reg(reg_id) {
            return SbiRet::invalid_param();
        }
        let hart = HartId::current();
        let Some(xlen) = hart.supervisor_xlen() else {
            return SbiRet::failed();
        };
        let width = match self.probe_width(hart, reg_id) {
            Ok(Some(width)) => width,
            Ok(None) => return SbiRet::not_supported(),
            Err(error) => return Self::map_backend_error(error),
        };
        match self.backend.read(hart, reg_id) {
            Ok(value) => {
                let value = if width == 32 {
                    u64::from(value as u32)
                } else {
                    value
                };
                let value = match xlen {
                    Xlen::X32 => value as u32 as usize,
                    Xlen::X64 => value as usize,
                };
                SbiRet::success(value)
            }
            Err(error) => Self::map_backend_error(error),
        }
    }

    fn read_hi(&self, reg_id: u32) -> SbiRet {
        if Self::is_reserved_reg(reg_id) {
            return SbiRet::invalid_param();
        }
        let hart = HartId::current();
        let Some(xlen) = hart.supervisor_xlen() else {
            return SbiRet::failed();
        };
        let width = match self.probe_width(hart, reg_id) {
            Ok(Some(width)) => width,
            Ok(None) => return SbiRet::not_supported(),
            Err(error) => return Self::map_backend_error(error),
        };
        if xlen == Xlen::X64 || width == 32 {
            return SbiRet::success(0);
        }
        match self.backend.read(hart, reg_id) {
            Ok(value) => SbiRet::success((value >> u32::BITS) as usize),
            Err(error) => Self::map_backend_error(error),
        }
    }

    fn write(&self, reg_id: u32, val: u64) -> SbiRet {
        if Self::is_reserved_reg(reg_id) {
            return SbiRet::invalid_param();
        }
        let hart = HartId::current();
        if Self::is_read_only_reg(reg_id) {
            return match self.probe_width(hart, reg_id) {
                Ok(Some(_)) => SbiRet::denied(),
                Ok(None) => SbiRet::not_supported(),
                Err(error) => Self::map_backend_error(error),
            };
        }
        match self.probe_width(hart, reg_id) {
            Ok(Some(32)) => {}
            Ok(Some(_)) => return SbiRet::failed(),
            Ok(None) => return SbiRet::not_supported(),
            Err(error) => return Self::map_backend_error(error),
        }
        match self.backend.write(hart, reg_id, val) {
            Ok(()) => SbiRet::success(0),
            Err(error) => Self::map_backend_error(error),
        }
    }
}
