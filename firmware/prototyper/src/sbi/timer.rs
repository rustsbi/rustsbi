//! SBI supervisor timer.

use super::pmu::{self, FirmwareEvent};
use runtime::{rustsbi, timer};

/// SBI TIME backed by Runtime's timer service.
pub(super) struct SbiTimer;

impl rustsbi::Timer for SbiTimer {
    fn _rustsbi_probe(&self) -> usize {
        usize::from(timer::get().is_some())
    }

    fn set_timer(&self, deadline: u64) {
        pmu::record(FirmwareEvent::SetTimer);
        let Some(timer) = timer::get() else {
            error!("SBI timer request failed: timer unavailable");
            crate::panic::halt_forever();
        };
        if let Err(error) = timer.set_deadline(deadline) {
            error!("SBI timer request failed: {error}");
            crate::panic::halt_forever();
        }
    }
}
