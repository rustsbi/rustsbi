//! System suspend.

use runtime::{
    hart::{HartId, HartState},
    rustsbi::{Hsm, SbiRet, Susp},
};
use sbi_spec::{hsm::suspend_type, susp::sleep_type};

use super::hsm::SbiHsm;

/// SBI System Suspend extension.
pub(super) struct SbiSuspend;

impl Susp for SbiSuspend {
    fn system_suspend(&self, sleep_type: u32, resume_addr: usize, opaque: usize) -> SbiRet {
        if sleep_type != sleep_type::SUSPEND_TO_RAM {
            return SbiRet::invalid_param();
        }
        let current_hart = HartId::current();
        for hart in HartId::all() {
            if hart != current_hart && hart.state() != HartState::Stopped {
                return SbiRet::denied();
            }
        }
        SbiHsm.hart_suspend(suspend_type::NON_RETENTIVE, resume_addr, opaque)
    }
}
