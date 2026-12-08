//! System reset.
//!
//! # References
//!
//! - Specification: [RISC-V SBI SRST extension](https://docs.riscv.org/reference/sbi/v3.0/ext-sys-reset.html)
//!   — reset types, reasons, and error semantics.

use alloc::boxed::Box;
use runtime::{
    Error,
    rustsbi::{self, SbiRet},
    sync::SpinLock,
};

use crate::driver::reset::{ResetDevice, ResetReason, ResetRequest, ResetType};

/// SBI system-reset extension over a selected reset device.
pub(super) struct SbiReset {
    device: SpinLock<Box<dyn ResetDevice>>,
}

impl SbiReset {
    pub(super) fn new(device: Box<dyn ResetDevice>) -> Self {
        Self {
            device: SpinLock::new(device),
        }
    }

    /// Parses and validates the raw SBI reset parameters.
    fn parse_request(reset_type: u32, reset_reason: u32) -> Option<ResetRequest> {
        use runtime::rustsbi::spec::srst::{
            RESET_REASON_NO_REASON, RESET_REASON_SYSTEM_FAILURE, RESET_TYPE_COLD_REBOOT,
            RESET_TYPE_SHUTDOWN, RESET_TYPE_WARM_REBOOT,
        };

        let reset_type = match reset_type {
            RESET_TYPE_SHUTDOWN => ResetType::Shutdown,
            RESET_TYPE_COLD_REBOOT => ResetType::ColdReboot,
            RESET_TYPE_WARM_REBOOT => ResetType::WarmReboot,
            0xf000_0000..=0xffff_ffff => ResetType::VendorSpecific(reset_type),
            _ => return None,
        };
        let reset_reason = match reset_reason {
            RESET_REASON_NO_REASON => ResetReason::NoReason,
            RESET_REASON_SYSTEM_FAILURE => ResetReason::SystemFailure,
            0xe000_0000..=0xefff_ffff => ResetReason::SbiSpecific(reset_reason),
            0xf000_0000..=0xffff_ffff => ResetReason::VendorSpecific(reset_reason),
            _ => return None,
        };
        Some(ResetRequest {
            reset_type,
            reset_reason,
        })
    }
}

impl rustsbi::Reset for SbiReset {
    fn system_reset(&self, reset_type: u32, reset_reason: u32) -> SbiRet {
        let Some(request) = Self::parse_request(reset_type, reset_reason) else {
            return SbiRet::invalid_param();
        };
        match self.device.lock().system_reset(request) {
            Err(Error::InvalidParam) => SbiRet::invalid_param(),
            Err(_) => SbiRet::failed(),
        }
    }
}
