//! Discovery and initialization of core timer, IPI, CLINT, and interrupt-controller devices.

use alloc::{boxed::Box, string::String, vec::Vec};
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
    ipi::{self, Ipi, IpiDevice, Software},
    memory::{PhysAddrRange, RegRange},
    timer::{self, TimerDevice},
};

use crate::driver::{
    aclint, clint,
    imsic::{self, ImsicIpi},
    mswi::{self, Mswi},
    mtimer::{self, Mtimer},
    plicsw::{self, PlicSw},
    plmt::{self, Plmt},
    qemu_aplic, thead_plic,
};

const QEMU_VIRT_MODEL: &str = "riscv-virtio,qemu";

#[derive(Default)]
struct TimerSelection {
    plmt: Option<RegRange>,
    aclint: Vec<mtimer::Desc>,
}

#[derive(Default)]
struct IpiSelection {
    plicsw: Option<RegRange>,
    aclint: Option<mswi::Desc>,
    imsic: Option<(imsic::Desc, String)>,
}

#[derive(Default)]
struct IrqchipSelection {
    machine_aplic: Option<(RegRange, String)>,
    machine_aplic_delegated: bool,
    thead_plic: Option<RegRange>,
}

/// Parsed core timer, IPI, CLINT, and interrupt-controller descriptions pending MMIO acquisition.
#[derive(Default)]
pub(super) struct Selection {
    timer: TimerSelection,
    ipi: IpiSelection,
    clint: Option<(clint::Desc, String)>,
    irqchip: IrqchipSelection,
}

impl Selection {
    /// Reports whether both PLMT and PLICSW are present to form the Andes timer/IPI pair.
    pub(super) fn uses_plmt_timer(&self) -> bool {
        self.timer.plmt.is_some() && self.ipi.plicsw.is_some()
    }
}

/// Parses enabled nodes in device-tree order before initializing any device.
pub(super) fn describe(fdt: &DeviceTreeView<'_>) -> Result<Selection> {
    let mut selected = Selection::default();
    fdt.try_for_each_enabled_node(|node, _, path| describe_node(&mut selected, fdt, node, path))?;
    Ok(selected)
}

fn describe_node<'tree>(
    selected: &mut Selection,
    fdt: &DeviceTreeView<'tree>,
    node: FdtNode<'_, 'tree>,
    source_path: &[&str],
) -> Result<()> {
    let Some(compatibles) = node.compatible() else {
        return Ok(());
    };
    for compatible in compatibles.all() {
        match compatible {
            plmt::COMPATIBLE => {
                let registers = fdt.reg(node)?;
                set_unique(&mut selected.timer.plmt, registers)?;
            }
            aclint::MTIMER_COMPATIBLE => {
                let description = aclint::describe_mtimer(fdt, node, mtimer::MmioAccess::Native)?;
                selected.timer.aclint.push(description);
            }
            aclint::THEAD_MTIMER_COMPATIBLE => {
                let description = aclint::describe_mtimer(fdt, node, mtimer::MmioAccess::Word32)?;
                selected.timer.aclint.push(description);
            }
            plicsw::COMPATIBLE => {
                let registers = fdt.reg(node)?;
                set_unique(&mut selected.ipi.plicsw, registers)?;
            }
            value if aclint::MSWI_COMPATIBLES.contains(&value) => {
                let description = aclint::describe_mswi(fdt, node)?;
                set_unique(&mut selected.ipi.aclint, description)?;
            }
            imsic::COMPATIBLE => {
                // A supervisor-only IMSIC still consumes this match.
                if let Some(description) = imsic::describe(fdt, node)? {
                    set_unique(
                        &mut selected.ipi.imsic,
                        (description, absolute_path(source_path)),
                    )?;
                }
            }
            value if clint::COMPATIBLES.contains(&value) => {
                let clint = clint::describe(fdt, node, value)?;
                set_unique(&mut selected.clint, (clint, absolute_path(source_path)))?;
            }
            "riscv,aplic" if node.property("riscv,children").is_some() => {
                let registers = fdt.reg(node)?;
                set_unique(
                    &mut selected.irqchip.machine_aplic,
                    (registers, absolute_path(source_path)),
                )?;
                selected.irqchip.machine_aplic_delegated =
                    node.property("riscv,delegate").is_some()
                        || node.property("riscv,delegation").is_some();
            }
            value if thead_plic::COMPATIBLES.contains(&value) => {
                let registers = fdt.reg(node)?;
                set_unique(&mut selected.irqchip.thead_plic, registers)?;
            }
            _ => continue,
        }
        break;
    }
    Ok(())
}

/// Initializes the platform's timer and interrupt devices, appending any
/// M-mode-exclusive PMP deny ranges and hidden FDT node paths.
pub(super) fn init(
    selected: Selection,
    model: &str,
    pmp_deny: &mut Vec<PhysAddrRange>,
    hidden_fdt_nodes: &mut Vec<String>,
) -> Result<()> {
    let uses_plmt_timer = selected.uses_plmt_timer();
    let Selection {
        timer,
        ipi,
        clint,
        irqchip,
    } = selected;

    if let Some(registers) = irqchip.thead_plic {
        thead_plic::enable_supervisor_access(registers)?;
    }

    let (clint_registers, clint_path, clint_ipi, clint_timer) = match clint {
        Some((desc, path)) => (
            Some(desc.registers.as_range()),
            Some(path),
            Some(desc.ipi),
            Some(desc.timer),
        ),
        None => (None, None, None, None),
    };

    // PLMT requires PLICSW; ACLINT MTIMER can pair with PLICSW, while CLINT MTIMER does not.
    let (timer_device, allow_plicsw): (Option<Box<dyn TimerDevice>>, bool) = if uses_plmt_timer {
        let registers = timer.plmt.expect("checked by uses_plmt_timer");
        (Some(Box::new(Plmt::init(registers)?)), true)
    } else if !timer.aclint.is_empty() {
        (Some(Mtimer::init_group(timer.aclint)?), true)
    } else if let Some(description) = clint_timer {
        (Some(Box::new(Mtimer::init(description)?)), false)
    } else {
        (None, false)
    };
    timer::init(timer_device)?;

    if let Some((imsic, imsic_path)) = ipi.imsic {
        let machine_files = imsic.machine_files_range();
        let hart_index_bits = imsic.hart_index_bits;
        match ImsicIpi::init(imsic) {
            Ok(device) => {
                if model == QEMU_VIRT_MODEL {
                    pmp_deny.extend(qemu_aplic::configure_aia(
                        irqchip.machine_aplic.as_ref().map(|(regs, _)| *regs),
                        clint_registers,
                        machine_files,
                        hart_index_bits,
                    )?);
                }
                ipi::init(Ipi::external(Box::new(device))?)?;

                // Hide M-mode interrupt nodes only after IMSIC becomes active,
                // so software fallback leaves them visible to the next stage.
                if let Some(path) = clint_path {
                    hidden_fdt_nodes.push(path);
                }
                hidden_fdt_nodes.push(imsic_path);
                if irqchip.machine_aplic_delegated
                    && let Some((_, aplic_path)) = irqchip.machine_aplic
                {
                    hidden_fdt_nodes.push(aplic_path);
                }
                return Ok(());
            }
            Err(Error::NotSupported) => {}
            Err(error) => return Err(error),
        }
    }

    let plicsw = ipi.plicsw.filter(|_| allow_plicsw);
    let ipi_device: Option<Box<dyn IpiDevice<Software>>> = match (plicsw, ipi.aclint, clint_ipi) {
        (Some(registers), _, _) => Some(Box::new(PlicSw::init(registers)?)),
        (None, Some(mswi), _) => Some(Box::new(Mswi::init(mswi)?)),
        (None, None, Some(clint)) => Some(Box::new(Mswi::init(clint)?)),
        (None, None, None) => None,
    };
    if let Some(device) = ipi_device {
        ipi::init(Ipi::software(device)?)?;
    }
    Ok(())
}

fn set_unique<T>(slot: &mut Option<T>, value: T) -> Result<()> {
    if slot.replace(value).is_some() {
        return Err(Error::InvalidParam);
    }
    Ok(())
}

fn absolute_path(segments: &[&str]) -> String {
    let mut path = String::new();
    for segment in segments
        .iter()
        .copied()
        .filter(|segment| *segment != "/" && !segment.is_empty())
    {
        path.push('/');
        path.push_str(segment);
    }
    if path.is_empty() {
        String::from("/")
    } else {
        path
    }
}
