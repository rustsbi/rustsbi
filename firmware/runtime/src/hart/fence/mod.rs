//! Instruction and address-translation fences on the current hart and across harts via firmware IPIs.
//!
//! [Supervisor translation fences](https://docs.riscv.org/reference/isa/v20260120/priv/supervisor.html#norm:sfence-vma_op)
//! and [hypervisor translation fences](https://docs.riscv.org/reference/isa/v20260120/priv/hypervisor.html#hfence.vma).

mod flusher;
mod hw;

use riscv_csr_spec::standard::isa::{
    privileged::hypervisor::GuestAddressSpace, values::xlen::Xlen,
};

use crate::{Error, Result, instruction};

pub use flusher::{flush_remote, set_observer, set_remote_observer};
pub(crate) use flusher::{handle_ipi, init_remote};
pub use hw::current_guest_vmid;
pub(crate) use hw::init_current_hypervisor;

/// Architectural 4 KiB page size used by page-granularity translation flushes.
const PAGE_SIZE: usize = 4096;

const fn check_asid(asid: usize, xlen: Xlen) -> Result<()> {
    let limit = match xlen {
        Xlen::X32 => 1usize << 9,
        Xlen::X64 => 1usize << 16,
    };
    if asid < limit {
        Ok(())
    } else {
        Err(Error::InvalidParam)
    }
}

const fn check_vmid(vmid: usize, xlen: Xlen, invalid: Error) -> Result<()> {
    if vmid <= GuestAddressSpace::max_vmid_for(xlen) {
        Ok(())
    } else {
        Err(invalid)
    }
}

/// Addresses covered by an address-translation flush.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlushRange {
    /// All addresses in the specified translation context.
    All,
    /// Page addresses stepping by [`PAGE_SIZE`] across `size` bytes, wrapping on overflow.
    Pages {
        /// The first page address.
        start: usize,
        /// The extent in bytes. Zero selects no pages.
        size: usize,
    },
}

impl FlushRange {
    /// Reports whether this range covers zero pages.
    #[inline]
    pub const fn is_empty(self) -> bool {
        matches!(self, Self::Pages { size: 0, .. })
    }

    pub(super) fn iter_pages(self) -> Option<impl Iterator<Item = usize>> {
        let Self::Pages { start, size } = self else {
            return None;
        };
        Some(
            (0..size)
                .step_by(PAGE_SIZE)
                .map(move |offset| start.wrapping_add(offset)),
        )
    }
}

/// A local instruction or address-translation fence operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FenceOp {
    /// Synchronizes subsequent instruction fetches with stores already visible to this hart.
    Instruction,
    /// Synchronizes supervisor virtual address translations (`sfence.vma`).
    Supervisor {
        /// The supervisor virtual addresses to synchronize.
        range: FlushRange,
        /// The ASID to synchronize, or `None` to include all ASIDs.
        asid: Option<usize>,
    },
    /// Synchronizes guest physical address translations (`hfence.gvma`).
    GuestPhysical {
        /// The guest physical byte addresses to synchronize.
        range: FlushRange,
        /// The VMID to synchronize, or `None` to include all VMIDs.
        vmid: Option<usize>,
    },
    /// Synchronizes guest virtual address translations for one guest (`hfence.vvma`).
    GuestVirtual {
        /// The guest virtual addresses to synchronize.
        range: FlushRange,
        /// The ASID to synchronize, or `None` to include all ASIDs.
        asid: Option<usize>,
        /// The VMID identifying the guest address space (derived from `hgatp`).
        vmid: usize,
    },
}

impl FenceOp {
    /// Reports whether this operation flushes zero pages.
    #[inline]
    pub const fn is_empty(self) -> bool {
        match self {
            Self::Instruction => false,
            Self::Supervisor { range, .. }
            | Self::GuestPhysical { range, .. }
            | Self::GuestVirtual { range, .. } => range.is_empty(),
        }
    }

    /// Validates this operation's ASID and VMID fields against a target hart's supervisor `xlen`.
    pub const fn validate_for(self, xlen: Option<Xlen>) -> Result<()> {
        match self {
            Self::Instruction
            | Self::Supervisor { asid: None, .. }
            | Self::GuestPhysical { vmid: None, .. } => Ok(()),
            Self::Supervisor {
                asid: Some(asid), ..
            } => match xlen {
                Some(xlen) => check_asid(asid, xlen),
                None => Err(Error::InvalidParam),
            },
            Self::GuestPhysical {
                vmid: Some(vmid), ..
            } => match xlen {
                Some(xlen) => check_vmid(vmid, xlen, Error::InvalidParam),
                None => Err(Error::InvalidParam),
            },
            Self::GuestVirtual { asid, vmid, .. } => {
                let Some(xlen) = xlen else {
                    return Err(Error::InvalidParam);
                };
                if let Some(asid) = asid
                    && let Err(error) = check_asid(asid, xlen)
                {
                    return Err(error);
                }
                check_vmid(vmid, xlen, Error::NotSupported)
            }
        }
    }

    /// Executes this fence on the current hart.
    pub fn execute(self) -> Result<()> {
        match self {
            Self::Instruction => {
                instruction::fence_i();
                Ok(())
            }
            Self::Supervisor { range, asid } => {
                hw::sfence_vma(range, asid);
                Ok(())
            }
            Self::GuestPhysical { range, vmid } => hw::hfence_gvma(range, vmid),
            Self::GuestVirtual { range, asid, vmid } => hw::hfence_vvma(range, asid, vmid),
        }
    }
}
