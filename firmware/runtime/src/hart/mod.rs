//! RISC-V hart identity, ISA capabilities, per-hart storage, lifecycle, and per-hart primitives.
//!
//! SBI HSM policy and ABI translation belong to the firmware.

pub mod debug;
pub mod fence;
mod isa;
pub(crate) mod local;
pub mod pmu;
mod set;
mod stage;
mod state;
pub mod supervisor_feature;
pub(crate) mod topology;
pub mod wakeup;

pub use crate::instruction::wait_for_interrupt;
pub use csr::standard::isa::values::xlen::Xlen;
pub use isa::{HartIsa, IsaExtensions};
pub(crate) use isa::{apply_declared_isa, init_current as init_current_isa};
pub(crate) use local::hart_local;
pub use set::HartSet;
pub use state::{HartState, stop, suspend_non_retentive, suspend_retentive};
pub(crate) use state::{enter_park_loop, stage_boot_entry};
pub(crate) use topology::{
    HartEntry, STACK_HEADER_BYTES, is_published as topology_is_published, locate_stack,
    publish as publish_topology,
};
pub use topology::{PerHart, PerHartCell};

/// A validated RISC-V hart identifier.
///
/// Hardware IDs may be sparse. Runtime assigns each enabled hart a compact
/// index once during boot; devices and SBI handoffs retain the hardware ID.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct HartId {
    raw: usize,
    index: usize,
}

impl HartId {
    #[inline]
    const fn from_parts(raw: usize, index: usize) -> Self {
        Self { raw, index }
    }

    /// Returns the hardware identifier (`mhartid`) used by platform devices and SBI.
    #[inline]
    pub const fn raw(self) -> usize {
        self.raw
    }

    /// Returns the compact index used by per-hart software storage.
    #[inline]
    pub const fn index(self) -> usize {
        self.index
    }
}
