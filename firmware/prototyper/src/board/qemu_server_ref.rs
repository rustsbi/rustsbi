//! QEMU `riscv-server-ref` board hooks: FDT-driven M-level APLIC delegation and
//! ACLINT/AIA PMP isolation.
//!
//! # References
//!
//! - Specification: [RISC-V Server Platform 1.0](https://github.com/riscv-non-isa/riscv-server-platform)
//!   and [RISC-V AIA 1.0](https://docs.riscv.org/reference/aia/_attachments/riscv-interrupts.pdf).
//! - Reference machine: [QEMU `riscv-server-ref`](https://gitlab.com/qemu-project/qemu/-/blob/v11.2.0/hw/riscv/server_platform_ref.c)
//!   — M/S APLIC and IMSIC topology, `riscv,aclint-mtimer` layout, and `qemu,riscv-server-ref` root binding.

use alloc::vec::Vec;
use runtime::{
    Error, Result,
    boot::{ColdbootHandoff, DeviceTreeView},
    ipi,
    memory::PhysAddrRange,
};

use super::{Board, VendorDevices};
use crate::{devicetree::is_compatible, driver::core_devices};

const COMPATIBLE: &str = "qemu,riscv-server-ref";

/// Reports whether `fdt` describes a QEMU `riscv-server-ref` machine.
pub(super) fn detect(fdt: &DeviceTreeView<'_>) -> bool {
    is_compatible(fdt.root(), &[COMPATIBLE])
}

/// QEMU `riscv-server-ref` board hooks.
pub(super) struct QemuServerRef;

impl Board for QemuServerRef {
    fn init(
        &self,
        fdt: &DeviceTreeView<'_>,
        handoff: &mut ColdbootHandoff,
    ) -> Result<Option<VendorDevices>> {
        if !ipi::uses_imsic() {
            return Ok(None);
        }
        let topology = core_devices::aia_topology(fdt)?;
        let aplic = topology.machine_aplic.ok_or(Error::InvalidParam)?;
        let imsic = topology.imsic_files.ok_or(Error::InvalidParam)?;
        let supervisor = topology.supervisor_imsic.ok_or(Error::InvalidParam)?;
        let sources = topology.delegated_sources.ok_or(Error::InvalidParam)?;

        super::qemu_virt::delegate_aplic(aplic, topology.machine_imsic, supervisor, sources)?;

        handoff.deny_pmp(aplic.as_range());
        handoff.deny_pmp(imsic);
        let (mswi, mut aclint) = core_devices::aclint_ranges(fdt)?;
        if let Some(mswi) = mswi {
            aclint.push(mswi);
        }
        for range in coalesce_ranges(aclint)? {
            handoff.deny_pmp(range);
        }
        Ok(None)
    }
}

/// Sorts and merges contiguous or overlapping physical ranges so adjacent
/// `mtimecmp` and `mtime` register slices collapse into a single aligned PMP window.
fn coalesce_ranges(mut ranges: Vec<PhysAddrRange>) -> Result<Vec<PhysAddrRange>> {
    ranges.sort_unstable_by_key(|range| (range.start(), range.end()));
    let mut merged: Vec<PhysAddrRange> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if let Some(last) = merged.last_mut()
            && range.start() <= last.end()
        {
            let end = last.end().max(range.end());
            *last = PhysAddrRange::new(last.start(), end)?;
            continue;
        }
        merged.push(range);
    }
    Ok(merged)
}
