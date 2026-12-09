//! ACLINT MSWI and MTIMER Device Tree bindings and descriptions.
//!
//! # References
//!
//! - Specification: [RISC-V ACLINT 1.0](https://github.com/riscvarchive/riscv-aclint/blob/4e570bfd3201f2c09e5afd290b5091526b0f099a/riscv-aclint.adoc) —
//!   sections 2 and 3 define the MTIMER and MSWI register maps and
//!   device-local HART indices.
//! - QEMU virt binding convention:
//!   [ACLINT FDT generation](https://github.com/qemu/qemu/blob/99e54ab5e7a6efc945af6d5661842155d1f3fc7a/hw/riscv/virt.c) —
//!   the unlabelled MTIMER `reg` order and the `interrupts-extended`
//!   pair order used for device-local register slots.
//! - Reference implementation:
//!   [OpenSBI MTIMER FDT driver](https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/lib/utils/timer/fdt_timer_mtimer.c)
//!   and [MSWI FDT driver](https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/lib/utils/ipi/fdt_ipi_mswi.c)
//!   define the supported compatible strings and resource binding.
//!
//! The ACLINT specification defines device-local hart indices. This adapter
//! supports the QEMU `virt,aclint=on` convention, where the position of each
//! `interrupts-extended` pair is that hart's slot in the device register map.

use alloc::vec::Vec;
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
    memory::{PhysAddrRange, RegRange},
};

use crate::devicetree::CpuIntcMap;

use super::{
    hart_slot::HartSlotMap,
    mswi,
    mtimer::{self, MmioAccess},
};

const ACLINT_MAX_HARTS: usize = 4095;
const LEGACY_MTIMECMP_REG_INDEX: usize = 1;

/// ACLINT software interrupts use local interrupt cause 3.
const MSWI_INTERRUPT_ID: u32 = 3;
/// ACLINT timer interrupts use local interrupt cause 7.
const MTIMER_INTERRUPT_ID: u32 = 7;

pub(super) const MSWI_COMPATIBLES: [&str; 2] = ["riscv,aclint-mswi", "thead,c900-aclint-mswi"];
pub(super) const MTIMER_COMPATIBLE: &str = "riscv,aclint-mtimer";
pub(super) const THEAD_MTIMER_COMPATIBLE: &str = "thead,c900-aclint-mtimer";

pub(super) fn describe_mswi(
    fdt: &DeviceTreeView<'_>,
    node: FdtNode<'_, '_>,
    intc_map: &CpuIntcMap,
) -> Result<mswi::Desc> {
    let registers = fdt.reg(node)?;
    let hart_slots = hart_slots(intc_map, node, MSWI_INTERRUPT_ID)?;
    if !hart_slots.covers_all_enabled() {
        return Err(Error::InvalidParam);
    }
    Ok(mswi::Desc {
        registers,
        hart_slots,
    })
}

pub(super) fn describe_mtimer(
    fdt: &DeviceTreeView<'_>,
    node: FdtNode<'_, '_>,
    intc_map: &CpuIntcMap,
    access: MmioAccess,
) -> Result<mtimer::Desc> {
    let (compare, time) = mtimer_ranges(fdt, node)?;
    let hart_slots = hart_slots(intc_map, node, MTIMER_INTERRUPT_ID)?;
    Ok(mtimer::Desc {
        compare,
        time,
        hart_slots,
        access,
    })
}

/// Collects the physical register ranges of enabled ACLINT MSWI and MTIMER nodes
/// from `fdt` for board-level PMP validation.
pub(super) fn collect_ranges(
    fdt: &DeviceTreeView<'_>,
) -> Result<(Option<PhysAddrRange>, Vec<PhysAddrRange>)> {
    let mut mswi = None;
    let mut mtimers = Vec::new();
    fdt.try_for_each_enabled_node(|node, _, _| {
        let Some(compatibles) = node.compatible() else {
            return Ok(());
        };
        for compatible in compatibles.all() {
            match compatible {
                MTIMER_COMPATIBLE | THEAD_MTIMER_COMPATIBLE => {
                    let (compare, time) = mtimer_ranges(fdt, node)?;
                    mtimers.push(compare.as_range());
                    if let Some(time) = time {
                        mtimers.push(time.as_range());
                    }
                    break;
                }
                value if MSWI_COMPATIBLES.contains(&value) => {
                    if mswi.replace(fdt.reg(node)?.as_range()).is_some() {
                        return Err(Error::InvalidParam);
                    }
                    break;
                }
                _ => {}
            }
        }
        Ok(())
    })?;
    Ok((mswi, mtimers))
}

fn hart_slots(
    intc_map: &CpuIntcMap,
    node: FdtNode<'_, '_>,
    interrupt_id: u32,
) -> Result<HartSlotMap> {
    let sources = intc_map.resolve_interrupts_extended(node)?;
    let hart_count = sources.len();
    if hart_count > ACLINT_MAX_HARTS {
        return Err(Error::InvalidParam);
    }

    let mut hart_slots = HartSlotMap::table(hart_count);
    for source in sources {
        if source.interrupt_id != interrupt_id {
            return Err(Error::InvalidParam);
        }
        let Some(hart) = source.hart else {
            continue;
        };
        if !source.controller_enabled {
            return Err(Error::InvalidParam);
        }
        hart_slots.insert(hart, source.index)?;
    }
    Ok(hart_slots)
}

/// Resolves MTIME and MTIMECMP register ranges.
///
/// Named bindings use their declared names. QEMU's unlabelled ACLINT binding
/// uses `reg[0]` for MTIME and `reg[1]` for MTIMECMP.
fn mtimer_ranges(
    fdt: &DeviceTreeView<'_>,
    node: FdtNode<'_, '_>,
) -> Result<(RegRange, Option<RegRange>)> {
    if node.property("reg-names").is_some() {
        let compare = fdt
            .reg_by_name(node, "mtimecmp")?
            .ok_or(Error::InvalidParam)?;
        let time = fdt.reg_by_name(node, "mtime")?;
        return Ok((compare, time));
    }

    let registers = fdt.regs(node)?;
    let compare = registers
        .get(LEGACY_MTIMECMP_REG_INDEX)
        .copied()
        .ok_or(Error::InvalidParam)?;
    Ok((compare, Some(registers[0])))
}
