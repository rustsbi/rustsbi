//! RISC-V hart identity, sets, local storage, and lifecycle.
//!
//! SBI HSM policy and ABI translation belong to the firmware.

use crate::{Error, Result};
use csr::{Read, standard::isa::privileged::machine::Mhartid};
pub mod debug;
mod error;
mod features;
pub mod fence;
mod isa;
mod lifecycle;
pub(crate) mod local;
pub mod pmu;
mod set;
mod state;
pub mod supervisor_feature;
mod topology;
mod wakeup;

pub use supervisor_feature::SupervisorFeature;

pub use crate::instruction::wait_for_interrupt;
pub use csr::standard::isa::values::xlen::Xlen;
pub(crate) use isa::init_current as init_current_isa;
pub use isa::{HartIsa, IsaExtensions};
pub(crate) use local::hart_local;
pub use features::{
    PrivilegedVersion, detect_performance_counters, detect_privileged_version, has_hypervisor,
    supervisor_xlen, supports_privilege,
};

pub use wakeup::{HartWake, install_wakeup, wakeup_installed};

pub(crate) use lifecycle::{HartEvent, WarmbootAction, take_local_event, warmboot_action};
pub use error::StartError;
pub use lifecycle::{
    HartState, can_receive_ipi, set_boot_target, start, status, stop_current,
    suspend_current_nonretentive, suspend_current_retentive,
};
pub use set::{HartSet, HartSetIter};
pub use topology::PerHart;
pub(crate) use topology::{HART_TABLE, HartEntry, STACK_HEADER_BYTES, publish};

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
    pub const fn raw(self) -> usize {
        self.raw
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

    /// Reports whether `self` can receive IPIs (started or retentive-suspended).
    #[inline]
    pub fn can_receive_ipi(self) -> bool {
        lifecycle::can_receive_ipi(self)
    }

    /// Returns the exclusive upper bound of the enabled hardware IDs.
    pub fn raw_id_limit() -> Result<usize> {
        Self::upper_bound()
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

#[inline]
pub(crate) fn current_hart() -> HartId {
    HartId::current().expect("BUG: current hart is not in the boot topology")
}
