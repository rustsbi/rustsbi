//! Machine software-interrupt register operations shared by MSWI layouts.
//!
//! # References
//!
//! - Specification: [RISC-V ACLINT 1.0](https://github.com/riscvarchive/riscv-aclint/blob/4e570bfd3201f2c09e5afd290b5091526b0f099a/riscv-aclint.adoc) —
//!   MSIP register layout and pending semantics.
//! - Reference implementation:
//!   [OpenSBI MSWI FDT driver](https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/lib/utils/ipi/fdt_ipi_mswi.c).

use core::mem::{align_of, size_of};
use runtime::{
    Error, Result,
    hart::HartId,
    ipi::{Acknowledge, IpiDevice, Software},
    memory::{MmioRegion, RegRange},
};

use super::hart_slot::HartSlotMap;

const MSIP_STRIDE: usize = size_of::<u32>();

/// A machine software-interrupt register window before acquisition.
pub(super) struct Desc {
    pub(super) registers: RegRange,
    pub(super) hart_slots: HartSlotMap,
}

/// A machine software-interrupt device backed by per-hart MSIP registers.
pub(super) struct Mswi {
    registers: MmioRegion,
    hart_slots: HartSlotMap,
}

impl Mswi {
    pub(super) fn init(description: Desc) -> Result<Self> {
        let size = description
            .hart_slots
            .slot_count()
            .checked_mul(MSIP_STRIDE)
            .ok_or(Error::InvalidAddress)?;
        let registers = description.registers.subrange(0, size)?;
        if !registers.has_aligned_bounds(align_of::<u32>()) {
            return Err(Error::InvalidParam);
        }
        Ok(Self {
            registers: MmioRegion::acquire(registers)?,
            hart_slots: description.hart_slots,
        })
    }

    fn set_pending(&self, hart: HartId, pending: bool) -> Result<()> {
        self.registers
            .write(
                self.hart_slots.offset(hart, MSIP_STRIDE)?,
                u32::from(pending).to_le(),
            )
            .map_err(|_| Error::Io)
    }
}

impl Acknowledge<Software> for Mswi {
    fn acknowledge(&self, _: &()) -> Result<bool> {
        self.set_pending(HartId::current(), false)?;
        Ok(true)
    }
}

impl IpiDevice<Software> for Mswi {
    fn send_ipi(&self, hart: HartId) -> Result<()> {
        self.set_pending(hart, true)
    }
}
