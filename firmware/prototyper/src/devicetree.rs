//! Shared FDT parsing helpers for Prototyper drivers and board code.

use alloc::vec::Vec;
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
    hart::HartId,
};

/// Finds the unique enabled node accepted by `parse`, returning [`Error::InvalidParam`]
/// if more than one enabled node matches.
pub(crate) fn find_unique<'view, 'tree, T>(
    fdt: &'view DeviceTreeView<'tree>,
    mut parse: impl FnMut(FdtNode<'view, 'tree>, Option<FdtNode<'view, 'tree>>) -> Result<Option<T>>,
) -> Result<Option<T>> {
    let mut found = None;
    fdt.try_for_each_enabled_node(|node, parent, _| {
        if let Some(value) = parse(node, parent)?
            && found.replace(value).is_some()
        {
            return Err(Error::InvalidParam);
        }
        Ok(())
    })?;
    Ok(found)
}

/// Finds the first enabled node accepted by `parse` in device-tree order.
pub(crate) fn find_first<'view, 'tree, T>(
    fdt: &'view DeviceTreeView<'tree>,
    mut parse: impl FnMut(FdtNode<'view, 'tree>) -> Result<Option<T>>,
) -> Result<Option<T>> {
    let mut found = None;
    fdt.try_for_each_enabled_node(|node, _, _| {
        if found.is_none() {
            found = parse(node)?;
        }
        Ok(())
    })?;
    Ok(found)
}

/// Reads one big-endian 32-bit property.
pub(crate) fn u32_property(node: FdtNode<'_, '_>, name: &str) -> Option<u32> {
    Some(u32::from_be_bytes(
        node.property(name)?.value.try_into().ok()?,
    ))
}

/// Reads a node's `phandle` or legacy `linux,phandle` property.
pub(crate) fn phandle(node: FdtNode<'_, '_>) -> Option<u32> {
    u32_property(node, "phandle").or_else(|| u32_property(node, "linux,phandle"))
}

/// Visits every `cpu` child node under `/cpus` with its parsed hardware hart ID.
pub(crate) fn for_each_cpu<'view, 'tree>(
    fdt: &'view DeviceTreeView<'tree>,
    mut f: impl FnMut(FdtNode<'view, 'tree>, usize) -> Result<()>,
) -> Result<()> {
    let cpus = fdt.find_enabled_node("/cpus").ok_or(Error::InvalidParam)?;
    for cpu in cpus
        .children()
        .filter(|node| node.name.split('@').next() == Some("cpu"))
    {
        let hart_id = DeviceTreeView::cpu_hart_id(cpu)?;
        f(cpu, hart_id)?;
    }
    Ok(())
}

/// Reports whether `node`'s `compatible` list contains any entry in `compatibles`.
pub(crate) fn is_compatible(node: FdtNode<'_, '_>, compatibles: &[&str]) -> bool {
    node.compatible()
        .is_some_and(|names| names.all().any(|name| compatibles.contains(&name)))
}

/// Decodes a property composed of fixed-size rows of big-endian cells.
pub(crate) fn property_rows<const COLUMNS: usize>(
    bytes: &[u8],
) -> Option<impl Iterator<Item = [u32; COLUMNS]> + '_> {
    let (cells, trailing_bytes) = bytes.as_chunks::<4>();
    let (rows, trailing_cells) = cells.as_chunks::<COLUMNS>();
    (trailing_bytes.is_empty() && trailing_cells.is_empty())
        .then(|| rows.iter().map(|row| row.map(u32::from_be_bytes)))
}

/// One resolved pair from a node's `interrupts-extended` property.
///
/// `index` retains the pair's 0-based position for ACLINT register and IMSIC
/// file indexing. `hart` is `None` if the CPU has no enabled hart record.
pub(crate) struct CpuInterruptSource {
    pub(crate) hart: Option<HartId>,
    pub(crate) controller_enabled: bool,
    pub(crate) interrupt_id: u32,
    pub(crate) index: u32,
}

/// Pre-indexed map from CPU `interrupt-controller` phandles to hart metadata.
pub(crate) struct CpuIntcMap {
    controllers: Vec<(u32, usize, bool)>,
}

impl CpuIntcMap {
    /// Scans `/cpus` once and records every `riscv,cpu-intc` node's phandle and hart ID.
    pub(crate) fn from_fdt(fdt: &DeviceTreeView<'_>) -> Result<Self> {
        let mut controllers = Vec::new();
        for_each_cpu(fdt, |cpu, hart_id| {
            controllers.extend(cpu.children().filter_map(|child| {
                if child.name.split('@').next() != Some("interrupt-controller")
                    || !is_compatible(child, &["riscv,cpu-intc"])
                {
                    return None;
                }
                let id = phandle(child)?;
                Some((id, hart_id, DeviceTreeView::node_is_enabled(child)))
            }));
            Ok(())
        })?;
        Ok(Self { controllers })
    }

    /// Resolves each `interrupts-extended` phandle on `node` to its CPU and hart position.
    pub(crate) fn resolve_interrupts_extended(
        &self,
        node: FdtNode<'_, '_>,
    ) -> Result<Vec<CpuInterruptSource>> {
        let property = node
            .property("interrupts-extended")
            .ok_or(Error::InvalidParam)?;
        if property.value.is_empty() {
            return Err(Error::InvalidParam);
        }
        let entries = property_rows::<2>(property.value).ok_or(Error::InvalidParam)?;
        entries
            .enumerate()
            .map(|(index, [phandle, interrupt_id])| {
                let &(_, hart_id, controller_enabled) = self
                    .controllers
                    .iter()
                    .find(|&&(id, _, _)| id == phandle)
                    .ok_or(Error::InvalidParam)?;
                Ok(CpuInterruptSource {
                    hart: HartId::from_raw(hart_id).ok(),
                    controller_enabled,
                    interrupt_id,
                    index: u32::try_from(index).map_err(|_| Error::InvalidParam)?,
                })
            })
            .collect()
    }
}
