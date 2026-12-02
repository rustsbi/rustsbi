//! RISC-V hart identity, sets, local storage, and lifecycle.
//!
//! SBI HSM policy and ABI translation belong to the firmware.

use crate::{Error, Result};
use csr::{Read, standard::isa::privileged::machine::Mhartid};
mod features;
mod lifecycle;
mod local;
mod set;
mod topology;
mod wakeup;

pub use crate::fence::VmidCapability;
pub use csr::standard::isa::values::xlen::Xlen;
pub use features::{
    PrivilegedVersion, detect_performance_counters, detect_privileged_version, has_hypervisor,
    init_vmid_capability, supervisor_xlen, supports_privilege, vmid_capability,
};

pub use wakeup::{HartWake, install_wakeup, wakeup_installed};

pub(crate) use lifecycle::{ControlTransfer, take_control_transfer};
pub(crate) use lifecycle::{HartEvent, current_hart, take_local_event};
pub use lifecycle::{
    HartState, StartOutcome, can_receive_ipi, resume_current_retentive, stage_boot_handoff, start,
    status, stop_current, suspend_current,
};
pub use lifecycle::{ResumeTicket, begin_nonretentive_resume};
pub use local::PerHart;
pub use set::{HartSet, HartSetIter};

pub(crate) use topology::HART_TABLE;
pub(crate) use topology::{HartEntry, publish};

/// A validated RISC-V hart identifier.
///
/// Hardware IDs may be sparse.
/// Runtime assigns each enabled hart a compact index once during boot; devices
/// and SBI handoffs retain the hardware ID.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct HartId {
    raw: usize,
    index: usize,
}

impl HartId {
    /// Reads and validates the current hart's `mhartid`.
    #[inline]
    pub fn current() -> Result<Self> {
        Self::from_raw(Mhartid::read().bits())
    }

    /// Validates a raw hardware hart identifier.
    #[inline]
    pub fn from_raw(raw: usize) -> Result<Self> {
        topology::from_raw(raw)
    }

    /// Returns the hardware identifier used by platform devices.
    #[inline]
    pub const fn as_usize(self) -> usize {
        self.raw
    }

    /// Returns the compact index used by per-hart software storage.
    #[inline]
    pub const fn index(self) -> usize {
        self.index
    }

    /// Returns the number of enabled harts, or zero before boot publication.
    pub fn count() -> usize {
        topology::count()
    }

    /// Iterates over enabled harts in ascending hardware-ID order.
    pub fn all() -> impl DoubleEndedIterator<Item = Self> + ExactSizeIterator {
        topology::all()
    }

    /// Returns the exclusive upper bound of the enabled hardware IDs.
    ///
    /// Returns [`Error::InvalidArgs`] if there are no enabled harts or the
    /// largest ID has no representable exclusive bound.
    pub fn upper_bound() -> Result<usize> {
        Self::all()
            .last()
            .and_then(|hart| hart.raw.checked_add(1))
            .ok_or(Error::InvalidArgs)
    }
}
