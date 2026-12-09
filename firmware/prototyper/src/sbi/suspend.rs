//! System suspend.

use runtime::{
    hart::{HartId, HartState},
    rustsbi::{SbiRet, Susp},
};
use sbi_spec::susp::sleep_type;

use super::hsm;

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
        hsm::suspend_non_retentive(resume_addr, opaque)
    }
}
