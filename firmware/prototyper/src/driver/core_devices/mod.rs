//! Discovery and initialization of core timer, IPI, CLINT, and interrupt-controller devices.

mod aclint;
mod clint;
mod hart_slot;
mod imsic;
mod mswi;
mod mtimer;
mod plicsw;
mod plmt;
mod thead_plic;

use alloc::{boxed::Box, string::String, vec::Vec};
use runtime::{
    Error, Result,
    boot::{ColdbootHandoff, DeviceTreeView, FdtNode},
    ipi::{self, IpiDevice, Software},
    memory::{PhysAddrRange, RegRange},
    timer::{self, TimerDevice},
};

use crate::devicetree::{CpuIntcMap, is_compatible};
pub(crate) use imsic::AddressLayout as ImsicLayout;
use imsic::ImsicIpi;
use mswi::Mswi;
use mtimer::Mtimer;
use plicsw::PlicSw;
use plmt::Plmt;

/// Discovers and initializes the platform's core irqchip, timer, and IPI devices,
/// recording any hidden M-mode FDT nodes on `handoff`.
pub(crate) fn init(fdt: &DeviceTreeView<'_>, handoff: &mut ColdbootHandoff) -> Result<()> {
    let mut devices = CoreDevices::describe(fdt)?;
    devices.init_irqchip()?;
    devices.init_timer()?;
    devices.init_ipi(handoff)?;
    Ok(())
}

/// Collects the physical register ranges of enabled ACLINT MSWI and MTIMER nodes
/// from `fdt` for board-level PMP validation.
pub(crate) fn aclint_ranges(
    fdt: &DeviceTreeView<'_>,
) -> Result<(Option<PhysAddrRange>, Vec<PhysAddrRange>)> {
    aclint::collect_ranges(fdt)
}

/// Machine-level AIA and CLINT resources discovered for board-level APLIC delegation.
pub(crate) struct AiaTopology {
    pub(crate) machine_aplic: Option<RegRange>,
    pub(crate) delegated_sources: Option<usize>,
    pub(crate) clint: Option<PhysAddrRange>,
    pub(crate) imsic_files: Option<PhysAddrRange>,
    pub(crate) machine_imsic: ImsicLayout,
    pub(crate) supervisor_imsic: Option<ImsicLayout>,
}

/// Recognizes delegation of the entire source range to the single child APLIC.
/// Leaves partial and multi-child routing untouched.
fn full_delegation(node: FdtNode<'_, '_>) -> Option<usize> {
    use crate::devicetree::u32_property;
    let child = u32_property(node, "riscv,children")?;
    let count = u32_property(node, "riscv,num-sources")?;
    let range = node
        .property("riscv,delegate")
        .or_else(|| node.property("riscv,delegation"))?
        .value;
    (range.len() == 12
        && range[..4] == child.to_be_bytes()
        && range[4..8] == 1u32.to_be_bytes()
        && range[8..] == count.to_be_bytes())
    .then_some(count as usize)
}

/// Scans `fdt` once for machine APLIC, CLINT, and IMSIC windows.
pub(crate) fn aia_topology(fdt: &DeviceTreeView<'_>) -> Result<AiaTopology> {
    let intc_map = CpuIntcMap::from_fdt(fdt)?;
    let mut machine_aplic = None;
    let mut delegated_sources = None;
    let mut clint = None;
    let mut imsic_desc = None;
    let mut supervisor_imsic = None;

    fdt.try_for_each_enabled_node(|node, _, _| {
        if is_compatible(node, &["riscv,aplic"]) && node.property("riscv,children").is_some() {
            set_unique(&mut machine_aplic, fdt.reg(node)?)?;
            delegated_sources = full_delegation(node);
        } else if is_compatible(node, &clint::COMPATIBLES) {
            set_unique(&mut clint, fdt.reg(node)?.as_range())?;
        } else if is_compatible(node, &[imsic::COMPATIBLE]) {
            if let Some(desc) = imsic::describe(fdt, node, &intc_map)? {
                set_unique(&mut imsic_desc, desc)?;
            } else if let Some(layout) = imsic::supervisor_layout(fdt, node, &intc_map)? {
                set_unique(&mut supervisor_imsic, layout)?;
            }
        }
        Ok(())
    })?;

    let imsic_desc = imsic_desc.ok_or(Error::InvalidParam)?;
    Ok(AiaTopology {
        machine_aplic,
        delegated_sources,
        clint,
        imsic_files: imsic_desc.machine_files_range(),
        machine_imsic: imsic_desc.layout,
        supervisor_imsic,
    })
}

enum MachineAplic {
    Direct,
    Delegated(String),
}

#[derive(Default)]
struct TimerCandidates {
    plmt: Option<plmt::Desc>,
    aclint: Vec<(Option<mtimer::Desc>, String)>,
}

#[derive(Default)]
struct IpiCandidates {
    plicsw: Option<RegRange>,
    aclint: Option<(mswi::Desc, String)>,
    imsic: Option<(imsic::Desc, String)>,
}

#[derive(Default)]
struct IrqchipCandidates {
    machine_aplic: Option<MachineAplic>,
    thead_plic: Option<RegRange>,
}

#[derive(Default)]
struct CoreDevices {
    timer: TimerCandidates,
    ipi: IpiCandidates,
    clint: Option<(clint::Desc, String)>,
    irqchip: IrqchipCandidates,
    allow_plicsw: bool,
}

impl CoreDevices {
    fn describe(fdt: &DeviceTreeView<'_>) -> Result<Self> {
        let intc_map = CpuIntcMap::from_fdt(fdt)?;
        let mut devices = Self::default();
        fdt.try_for_each_enabled_node(|node, _, path| {
            devices.describe_node(fdt, &intc_map, node, path)
        })?;
        Ok(devices)
    }

    fn describe_node<'tree>(
        &mut self,
        fdt: &DeviceTreeView<'tree>,
        intc_map: &CpuIntcMap,
        node: FdtNode<'_, 'tree>,
        source_path: &[&str],
    ) -> Result<()> {
        let Some(compatibles) = node.compatible() else {
            return Ok(());
        };
        for compatible in compatibles.all() {
            match compatible {
                plmt::COMPATIBLE => {
                    set_unique(&mut self.timer.plmt, plmt::describe(fdt, node)?)?;
                }
                aclint::MTIMER_COMPATIBLE => {
                    let description =
                        aclint::describe_mtimer(fdt, node, intc_map, mtimer::MmioAccess::Native)?;
                    self.timer
                        .aclint
                        .push((Some(description), absolute_path(source_path)));
                }
                aclint::THEAD_MTIMER_COMPATIBLE => {
                    let description =
                        aclint::describe_mtimer(fdt, node, intc_map, mtimer::MmioAccess::Word32)?;
                    self.timer
                        .aclint
                        .push((Some(description), absolute_path(source_path)));
                }
                plicsw::COMPATIBLE => {
                    let registers = fdt.reg(node)?;
                    set_unique(&mut self.ipi.plicsw, registers)?;
                }
                value if aclint::MSWI_COMPATIBLES.contains(&value) => {
                    let description = aclint::describe_mswi(fdt, node, intc_map)?;
                    set_unique(
                        &mut self.ipi.aclint,
                        (description, absolute_path(source_path)),
                    )?;
                }
                imsic::COMPATIBLE => {
                    // A supervisor-only IMSIC still consumes this match.
                    if let Some(description) = imsic::describe(fdt, node, intc_map)? {
                        set_unique(
                            &mut self.ipi.imsic,
                            (description, absolute_path(source_path)),
                        )?;
                    }
                }
                value if clint::COMPATIBLES.contains(&value) => {
                    let clint = clint::describe(fdt, node, value)?;
                    set_unique(&mut self.clint, (clint, absolute_path(source_path)))?;
                }
                "riscv,aplic" if node.property("riscv,children").is_some() => {
                    let delegated = node.property("riscv,delegate").is_some()
                        || node.property("riscv,delegation").is_some();
                    let aplic = if delegated {
                        MachineAplic::Delegated(absolute_path(source_path))
                    } else {
                        MachineAplic::Direct
                    };
                    set_unique(&mut self.irqchip.machine_aplic, aplic)?;
                }
                value if thead_plic::COMPATIBLES.contains(&value) => {
                    let registers = fdt.reg(node)?;
                    set_unique(&mut self.irqchip.thead_plic, registers)?;
                }
                _ => continue,
            }
            break;
        }
        Ok(())
    }

    fn init_irqchip(&self) -> Result<()> {
        if let Some(registers) = self.irqchip.thead_plic {
            thead_plic::enable_supervisor_access(registers)?;
        }
        Ok(())
    }

    fn init_timer(&mut self) -> Result<()> {
        // PLMT requires PLICSW; ACLINT MTIMER can pair with PLICSW, while CLINT MTIMER does not.
        let timer_device: Option<Box<dyn TimerDevice>> = if self.ipi.plicsw.is_some()
            && let Some(desc) = self.timer.plmt.take()
        {
            self.allow_plicsw = true;
            Some(Box::new(Plmt::init(desc)?))
        } else if !self.timer.aclint.is_empty() {
            self.allow_plicsw = true;
            let descriptions = self
                .timer
                .aclint
                .iter_mut()
                .filter_map(|(desc, _)| desc.take())
                .collect();
            Some(Mtimer::init_group(descriptions)?)
        } else if let Some((clint, _)) = &mut self.clint
            && let Some(description) = clint.timer.take()
        {
            self.allow_plicsw = false;
            Some(Box::new(Mtimer::init(description)?))
        } else {
            self.allow_plicsw = false;
            None
        };
        timer::init(timer_device)
    }

    fn init_ipi(&mut self, handoff: &mut ColdbootHandoff) -> Result<()> {
        if let Some((imsic, imsic_path)) = self.ipi.imsic.take() {
            match ImsicIpi::init(imsic) {
                Ok(device) => {
                    ipi::init_external(Box::new(device))?;

                    // Hide M-mode interrupt and timer nodes only after IMSIC becomes
                    // active, so software fallback leaves them visible to the next stage.
                    if let Some((_, clint_path)) = self.clint.take() {
                        handoff.hide_fdt_node(clint_path);
                    }
                    if let Some((_, mswi_path)) = self.ipi.aclint.take() {
                        handoff.hide_fdt_node(mswi_path);
                    }
                    for (_, mtimer_path) in self.timer.aclint.drain(..) {
                        handoff.hide_fdt_node(mtimer_path);
                    }
                    handoff.hide_fdt_node(imsic_path);
                    if let Some(MachineAplic::Delegated(aplic_path)) =
                        self.irqchip.machine_aplic.take()
                    {
                        handoff.hide_fdt_node(aplic_path);
                    }
                    return Ok(());
                }
                Err(Error::NotSupported) => {}
                Err(error) => return Err(error),
            }
        }

        let plicsw = self.ipi.plicsw.take().filter(|_| self.allow_plicsw);
        let aclint_ipi = self.ipi.aclint.take().map(|(mswi, _)| mswi);
        let clint_ipi = self.clint.take().map(|(clint, _)| clint.ipi);
        let ipi_device: Option<Box<dyn IpiDevice<Software>>> = match (plicsw, aclint_ipi, clint_ipi)
        {
            (Some(registers), _, _) => Some(Box::new(PlicSw::init(registers)?)),
            (None, Some(mswi), _) => Some(Box::new(Mswi::init(mswi)?)),
            (None, None, Some(clint)) => Some(Box::new(Mswi::init(clint)?)),
            (None, None, None) => None,
        };
        if let Some(device) = ipi_device {
            ipi::init_software(device)?;
        }
        Ok(())
    }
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
