//! SBI supervisor timer.

use super::pmu::{self, FirmwareEvent};
use runtime::{rustsbi, timer};

/// SBI TIME backed by Runtime's timer service.
pub(super) struct SbiTimer;

impl rustsbi::Timer for SbiTimer {
    fn _rustsbi_probe(&self) -> usize {
        usize::from(timer::is_available())
    }

    fn set_timer(&self, deadline: u64) {
        pmu::record(FirmwareEvent::SetTimer);
        if let Err(error) = timer::set_deadline(deadline) {
            error!("SBI timer request failed: {error}");
            runtime::irq::disable_local_and_halt();
        }
    }
}
