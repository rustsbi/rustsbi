//! Syscon poweroff and reboot driver.
//!
//! Each action uses a syscon provider and applies a masked register update.
//!
//! # References
//!
//! - Devicetree binding: [syscon poweroff](https://github.com/torvalds/linux/blob/a500db7819c50db59e55f1b4fa1c3baa5a2616f3/Documentation/devicetree/bindings/power/reset/syscon-poweroff.yaml)
//!   — poweroff properties and masked register update.
//! - Devicetree binding: [syscon reboot](https://github.com/torvalds/linux/blob/a500db7819c50db59e55f1b4fa1c3baa5a2616f3/Documentation/devicetree/bindings/power/reset/syscon-reboot.yaml)
//!   — reboot properties and priority selection.

use core::mem::{align_of, size_of};
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
    memory::{MmioRegion, RegRange, io_barrier},
};

use super::{ResetDevice, ResetReason, ResetRequest, ResetType};
use crate::devicetree::{find_first, is_compatible, phandle};

const POWEROFF_COMPATIBLE: &str = "syscon-poweroff";
const REBOOT_COMPATIBLE: &str = "syscon-reboot";

/// Discovers and initializes the highest-priority syscon poweroff/reboot actions.
pub(super) fn init(fdt: &DeviceTreeView<'_>) -> Result<Option<SysconReset>> {
    let mut poweroff = None;
    let mut reboot = None;
    fdt.try_for_each_enabled_node(|node, parent, _| {
        if is_compatible(node, &[POWEROFF_COMPATIBLE]) {
            consider(&mut poweroff, ActionDesc::from_node(fdt, node, parent)?);
        }
        if is_compatible(node, &[REBOOT_COMPATIBLE]) {
            consider(&mut reboot, ActionDesc::from_node(fdt, node, parent)?);
        }
        Ok(())
    })?;
    if poweroff.is_none() && reboot.is_none() {
        return Ok(None);
    }
    let poweroff_range = poweroff.as_ref().map(|desc| desc.registers);
    let poweroff = poweroff
        .map(|desc| SysconAction::init(desc, None))
        .transpose()?;
    let reboot = reboot
        .map(|desc| {
            let shared = poweroff_range
                .filter(|&range| range == desc.registers)
                .and(poweroff.as_ref());
            SysconAction::init(desc, shared)
        })
        .transpose()?;
    Ok(Some(SysconReset { poweroff, reboot }))
}

fn consider(selected: &mut Option<ActionDesc>, candidate: ActionDesc) {
    // Prefer the highest priority for this action; keep the first tie.
    if selected.is_none_or(|current| candidate.priority > current.priority) {
        *selected = Some(candidate);
    }
}

#[derive(Clone, Copy, Debug)]
struct ActionDesc {
    registers: RegRange,
    value: u32,
    mask: u32,
    priority: u32,
}

impl ActionDesc {
    fn from_node<'view, 'tree>(
        fdt: &'view DeviceTreeView<'tree>,
        node: FdtNode<'view, 'tree>,
        parent: Option<FdtNode<'view, 'tree>>,
    ) -> Result<Self> {
        let provider = Self::resolve_provider(fdt, node, parent)?;
        Self::validate_provider(provider)?;

        let offset = Self::read_u32(node, "offset")?.ok_or(Error::InvalidParam)?;
        let offset = usize::try_from(offset).map_err(|_| Error::InvalidAddress)?;
        if !offset.is_multiple_of(size_of::<u32>()) {
            return Err(Error::InvalidParam);
        }
        let (value, mask) = Self::value_and_mask(
            Self::read_u32(node, "value")?,
            Self::read_u32(node, "mask")?,
        )?;
        let registers = fdt.reg(provider)?.subrange(offset, size_of::<u32>())?;
        if !registers.start().is_aligned_to(align_of::<u32>()) {
            return Err(Error::InvalidParam);
        }
        Ok(Self {
            registers,
            value,
            mask,
            // The syscon reboot binding defaults `priority` to 192.
            priority: Self::read_u32(node, "priority")?.unwrap_or(192),
        })
    }

    fn value_and_mask(value: Option<u32>, mask: Option<u32>) -> Result<(u32, u32)> {
        match (value, mask) {
            (Some(value), Some(mask)) => Ok((value, mask)),
            (Some(value), None) | (None, Some(value)) => Ok((value, u32::MAX)),
            (None, None) => Err(Error::InvalidParam),
        }
    }

    fn read_u32(node: FdtNode<'_, '_>, name: &str) -> Result<Option<u32>> {
        node.property(name)
            .map(|property| {
                let bytes = property.value.try_into().map_err(|_| Error::InvalidParam)?;
                Ok(u32::from_be_bytes(bytes))
            })
            .transpose()
    }

    fn resolve_provider<'view, 'tree>(
        fdt: &'view DeviceTreeView<'tree>,
        node: FdtNode<'view, 'tree>,
        parent: Option<FdtNode<'view, 'tree>>,
    ) -> Result<FdtNode<'view, 'tree>> {
        match Self::read_u32(node, "regmap")? {
            Some(0 | u32::MAX) => Err(Error::InvalidParam),
            Some(target) => find_first(fdt, |candidate| {
                Ok((phandle(candidate) == Some(target)).then_some(candidate))
            })?
            .ok_or(Error::InvalidParam),
            None => parent.ok_or(Error::InvalidParam),
        }
    }

    fn validate_provider(node: FdtNode<'_, '_>) -> Result<()> {
        if !is_compatible(node, &["syscon"])
            || Self::read_u32(node, "reg-io-width")?.is_some_and(|width| width != 4)
            || node.property("big-endian").is_some()
        {
            return Err(Error::InvalidParam);
        }
        Ok(())
    }
}

/// A syscon reset device with optional poweroff and reboot actions.
pub(super) struct SysconReset {
    poweroff: Option<SysconAction>,
    reboot: Option<SysconAction>,
}

impl ResetDevice for SysconReset {
    fn system_reset(&mut self, request: ResetRequest) -> Result<!> {
        match (request.reset_type, request.reset_reason) {
            (ResetType::Shutdown, ResetReason::NoReason | ResetReason::SystemFailure) => self
                .poweroff
                .as_ref()
                .map_or(Err(Error::InvalidParam), SysconAction::execute),
            (
                ResetType::ColdReboot | ResetType::WarmReboot,
                ResetReason::NoReason | ResetReason::SystemFailure,
            ) => self
                .reboot
                .as_ref()
                .map_or(Err(Error::InvalidParam), SysconAction::execute),
            _ => Err(Error::InvalidParam),
        }
    }
}

struct SysconAction {
    registers: MmioRegion,
    value: u32,
    mask: u32,
}

impl SysconAction {
    fn init(description: ActionDesc, shared: Option<&Self>) -> Result<Self> {
        let ActionDesc {
            registers: range,
            value,
            mask,
            ..
        } = description;
        let registers = match shared {
            Some(action) => action.registers.clone(),
            None => MmioRegion::acquire(range)?,
        };
        Ok(Self {
            registers,
            value,
            mask,
        })
    }

    fn execute(&self) -> Result<!> {
        io_barrier();
        let Ok(old) = self.registers.read::<u32>(0) else {
            return Err(Error::Io);
        };
        let value = (u32::from_le(old) & !self.mask) | (self.value & self.mask);
        if self.registers.write(0, value.to_le()).is_err() {
            return Err(Error::Io);
        }
        io_barrier();
        Err(Error::Io)
    }
}
