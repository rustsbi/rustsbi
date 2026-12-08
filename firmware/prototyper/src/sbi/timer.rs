//! SBI supervisor timer.

use super::pmu::{firmware_event_code, pmu_firmware_counter_increment};
use runtime::{Error, rustsbi, timer};

/// SBI TIME backed by Runtime's timer.
pub struct SbiTimer;

impl rustsbi::Timer for SbiTimer {
    fn _rustsbi_probe(&self) -> usize {
        usize::from(timer::get().is_some())
    }

    fn set_timer(&self, deadline: u64) {
        pmu_firmware_counter_increment(firmware_event_code!(SET_TIMER));
        if let Err(error) = timer::get()
            .ok_or(Error::NotSupported)
            .and_then(|timer| timer.set_deadline(deadline))
        {
            error!("SBI timer request failed: {error}");
            crate::fail::stop();
        }
    }
}
