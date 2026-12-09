//! SBI Hart State Management adapter.

use runtime::{
    Error, Result,
    hart::{self, HartId, HartState, Xlen},
    memory::PhysAddr,
    rustsbi::{Hsm, SbiRet},
    timer,
};
use sbi_spec::hsm::{hart_state, suspend_type};

use crate::harts;

/// SBI HSM extension composed from platform policy and Runtime hart mechanism.
pub(super) struct SbiHsm;

/// Performs SBI non-retentive hart suspend for HSM and SUSP extensions.
pub(super) fn suspend_non_retentive(resume_addr: usize, opaque: usize) -> SbiRet {
    let hart = HartId::current();
    if hart.supervisor_xlen().is_none() {
        return SbiRet::failed();
    }
    let resume_addr = PhysAddr::new(resume_addr);
    if let Err(error) = SbiHsm::validate_entry_addr(hart, resume_addr) {
        return error;
    }
    // Non-retentive suspend discards the context that SSE completion would restore.
    if super::sse::has_running() {
        return SbiRet::failed();
    }
    match hart::suspend_non_retentive(resume_addr, opaque, super::pmu::reset_current) {
        Err(Error::InvalidAddress) => SbiRet::invalid_address(),
        Err(Error::NotSupported) => SbiRet::not_supported(),
        Err(_) => SbiRet::failed(),
    }
}

impl SbiHsm {
    /// Looks up a target hart by raw hardware ID and rejects harts already known to lack S-mode.
    fn target_hart(raw: usize) -> Result<HartId, SbiRet> {
        let hart = HartId::from_raw(raw).map_err(|_| SbiRet::invalid_param())?;
        if hart
            .isa()
            .is_some_and(|isa| isa.supervisor_xlen().is_none())
        {
            return Err(SbiRet::invalid_param());
        }
        Ok(hart)
    }

    /// Checks target-hart ABI alignment and SXL width; Runtime validates RAM/ROM and PMP.
    fn validate_entry_addr(hart: HartId, address: PhysAddr) -> Result<(), SbiRet> {
        let alignment = harts::instruction_alignment(hart);
        if !address.is_aligned_to(alignment)
            || (address.as_u64() > u64::from(u32::MAX) && hart.supervisor_xlen() == Some(Xlen::X32))
        {
            return Err(SbiRet::invalid_address());
        }
        Ok(())
    }
}

impl Hsm for SbiHsm {
    fn hart_start(&self, hartid: usize, start_addr: usize, opaque: usize) -> SbiRet {
        let hart = match Self::target_hart(hartid) {
            Ok(target) => target,
            Err(error) => return error,
        };
        let start_addr = PhysAddr::new(start_addr);
        if let Err(error) = Self::validate_entry_addr(hart, start_addr) {
            return error;
        }
        match hart.start(start_addr, opaque) {
            Ok(()) => SbiRet::success(0),
            Err(Error::InvalidAddress) => SbiRet::invalid_address(),
            Err(Error::AlreadyAvailable) => SbiRet::already_available(),
            Err(_) => SbiRet::failed(),
        }
    }

    #[inline]
    fn hart_stop(&self) -> SbiRet {
        if timer::is_available() && timer::set_deadline(u64::MAX).is_err() {
            return SbiRet::failed();
        }
        match hart::stop() {
            Err(_) => SbiRet::failed(),
        }
    }

    #[inline]
    fn hart_get_status(&self, hartid: usize) -> SbiRet {
        let hart = match Self::target_hart(hartid) {
            Ok(hart) => hart,
            Err(error) => return error,
        };
        let state = match hart.state() {
            HartState::Started => hart_state::STARTED,
            HartState::Stopped => hart_state::STOPPED,
            HartState::StartPending => hart_state::START_PENDING,
            HartState::Suspended => hart_state::SUSPENDED,
            HartState::ResumePending => hart_state::RESUME_PENDING,
        };
        SbiRet::success(state)
    }

    #[inline]
    fn hart_suspend(&self, suspend_type: u32, resume_addr: usize, opaque: usize) -> SbiRet {
        match suspend_type {
            suspend_type::RETENTIVE => match hart::suspend_retentive() {
                Ok(()) => SbiRet::success(0),
                Err(Error::NotSupported) => SbiRet::not_supported(),
                Err(_) => SbiRet::failed(),
            },
            suspend_type::NON_RETENTIVE => suspend_non_retentive(resume_addr, opaque),
            _ => SbiRet::invalid_param(),
        }
    }
}
