//! Inter-processor interrupts and firmware IPI delivery.
//!
//! # References
//!
//! - Specification: [RISC-V SBI IPI extension](https://docs.riscv.org/reference/sbi/v3.0/ext-ipi.html) —
//!   hart-mask handling and IPI delivery semantics.

#![forbid(unsafe_code)]

use super::features::hart_privilege_checked;
use super::pmu::{firmware_event_code, pmu_firmware_counter_increment};
use runtime::{
    hart::{self, HartId},
    ipi::{self, IpiEvent},
    rustsbi::{HartMask, Ipi, SbiRet},
};
use sbi_spec::binary::Error as SbiError;

/// An error returned by the SBI Send IPI function.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Error {
    /// At least one hart ID derived from `hart_mask_base` and `hart_mask`
    /// is invalid because the platform has not enabled it or it is unavailable
    /// to the supervisor.
    InvalidParam,
    /// The IPI request failed for an unspecified or unknown reason.
    Failed,
}

impl From<Error> for SbiError {
    fn from(error: Error) -> Self {
        match error {
            Error::InvalidParam => Self::InvalidParam,
            Error::Failed => Self::Failed,
        }
    }
}

/// SBI IPI extension.
///
/// The platform publishes this extension only after Runtime initializes IPI.
pub struct SbiIpi;

impl Ipi for SbiIpi {
    /// Sends IPIs to the specified harts.
    #[inline]
    fn send_ipi(&self, hart_mask: HartMask) -> SbiRet {
        pmu_firmware_counter_increment(firmware_event_code!(IPI_SENT));
        validate_hart_mask(hart_mask)?;
        let ipi = ipi::get().ok_or(Error::Failed)?;
        ipi.send(IpiEvent::Supervisor, active_target_harts(hart_mask))?;
        SbiRet::success(0)
    }
}

/// Validates an SBI hart mask without iterating over all enabled harts.
pub(super) fn validate_hart_mask(hart_mask: HartMask) -> Result<(), Error> {
    let (mask, base) = hart_mask.into_inner();
    if base != HartMask::IGNORE_MASK {
        // Reject an invalid mask before sending to any target.
        for bit in HartMask::from_mask_base(mask, 0) {
            let raw = base.checked_add(bit).ok_or(Error::InvalidParam)?;
            HartId::from_raw(raw).map_err(|_| Error::InvalidParam)?;
        }
    }
    Ok(())
}

/// Iterates over enabled, IPI-capable target harts matching `hart_mask`.
///
/// Stopped harts remain valid but are skipped.
/// Availability is checked as each hart is visited
/// and can change concurrently with hart lifecycle calls.
pub(super) fn active_target_harts(hart_mask: HartMask) -> impl Iterator<Item = HartId> {
    HartId::all().filter(move |hart| {
        hart_mask.has_bit(hart.as_usize())
            && hart_privilege_checked(*hart)
            && hart::can_receive_ipi(*hart)
    })
}
