#![forbid(unsafe_code)]

use alloc::{string::String, vec::Vec};
use runtime::{
    Error, FdtNode, PlatformView, Result, boot::DeviceTreeView, hart::HartId, node_is_enabled,
};

/// Finds the unique enabled node accepted by `parse`, returning [`Error::InvalidArgs`]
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
            return Err(Error::InvalidArgs);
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

/// A discovered resource and its absolute path in the source device tree.
///
/// The owned path lets the next-stage handoff omit the node after the
/// discovery view is released.
pub(crate) struct NodeSelection<T> {
    resource: T,
    source_path: String,
}

impl<T> NodeSelection<T> {
    pub(crate) fn new(resource: T, source_path: &[&str]) -> Self {
        Self {
            resource,
            source_path: absolute_path(source_path),
        }
    }

    pub(crate) fn resource(&self) -> &T {
        &self.resource
    }

    /// Returns the resource and the device-tree path that described it.
    pub(crate) fn into_parts(self) -> (T, String) {
        (self.resource, self.source_path)
    }
}

fn absolute_path(segments: &[&str]) -> String {
    let mut path = String::new();
    for segment in segments {
        if *segment == "/" || segment.is_empty() {
            continue;
        }
        path.push('/');
        path.push_str(segment);
    }
    if path.is_empty() {
        String::from("/")
    } else {
        path
    }
}

/// Reads one big-endian 32-bit property.
pub(crate) fn u32_property(node: FdtNode<'_, '_>, name: &str) -> Option<u32> {
    Some(u32::from_be_bytes(
        node.property(name)?.value.try_into().ok()?,
    ))
}

pub(crate) trait CompatiblePattern {
    fn matches(&self, name: &str) -> bool;
}

impl CompatiblePattern for &str {
    fn matches(&self, name: &str) -> bool {
        name == *self
    }
}

impl CompatiblePattern for &[&str] {
    fn matches(&self, name: &str) -> bool {
        self.contains(&name)
    }
}

impl<const N: usize> CompatiblePattern for &[&str; N] {
    fn matches(&self, name: &str) -> bool {
        self.as_slice().contains(&name)
    }
}

pub(crate) fn is_compatible(node: FdtNode<'_, '_>, compatible: impl CompatiblePattern) -> bool {
    node.compatible()
        .is_some_and(|names| names.all().any(|name| compatible.matches(name)))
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
/// `slot` retains the pair's original position for ACLINT register and IMSIC
/// file indexing. `hart` is `None` if the CPU has no enabled hart record.
pub(crate) struct CpuInterruptSource {
    pub(crate) hart: Option<HartId>,
    pub(crate) controller_enabled: bool,
    pub(crate) interrupt_id: u32,
    pub(crate) slot: u32,
    pub(crate) index: u32,
}

pub(crate) trait InterruptFdtView<'tree> {
    fn find_cpus<'a>(&'a self) -> Option<FdtNode<'a, 'tree>>;
    fn parse_hart_id(node: FdtNode<'_, '_>) -> Result<usize>;
}

impl<'tree> InterruptFdtView<'tree> for PlatformView<'tree> {
    fn find_cpus<'a>(&'a self) -> Option<FdtNode<'a, 'tree>> {
        self.find_enabled_node("/cpus")
    }
    fn parse_hart_id(node: FdtNode<'_, '_>) -> Result<usize> {
        PlatformView::hart_id(node)
    }
}

impl<'tree> InterruptFdtView<'tree> for DeviceTreeView<'tree> {
    fn find_cpus<'a>(&'a self) -> Option<FdtNode<'a, 'tree>> {
        self.find_enabled_node("/cpus")
    }
    fn parse_hart_id(node: FdtNode<'_, '_>) -> Result<usize> {
        DeviceTreeView::cpu_hart_id(node)
    }
}

/// Resolves each `interrupts-extended` phandle to its CPU and hart position.
pub(crate) fn resolve_interrupts_extended<'tree, V: InterruptFdtView<'tree>>(
    platform: &V,
    node: FdtNode<'_, '_>,
) -> Result<Vec<CpuInterruptSource>> {
    let property = node
        .property("interrupts-extended")
        .ok_or(Error::InvalidArgs)?;
    if property.value.is_empty() {
        return Err(Error::InvalidArgs);
    }
    let entries = property_rows::<2>(property.value).ok_or(Error::InvalidArgs)?;
    let controllers = cpu_interrupt_controllers(platform)?;
    entries
        .enumerate()
        .map(|(slot, [phandle, interrupt])| {
            let controller = controllers
                .iter()
                .find(|controller| controller.phandle == phandle)
                .ok_or(Error::InvalidArgs)?;
            let idx = u32::try_from(slot).map_err(|_| Error::InvalidArgs)?;
            Ok(CpuInterruptSource {
                hart: HartId::from_raw(controller.hart_id).ok(),
                controller_enabled: controller.enabled,
                interrupt_id: interrupt,
                slot: idx,
                index: idx,
            })
        })
        .collect()
}

/// Checks the `cpu` base name of a node selected from `/cpus` by the caller.
pub(crate) fn is_cpu_node(node: FdtNode<'_, '_>) -> bool {
    node.name.split('@').next() == Some("cpu")
}

struct CpuInterruptController {
    phandle: u32,
    hart_id: usize,
    enabled: bool,
}

fn cpu_interrupt_controllers<'tree, V: InterruptFdtView<'tree>>(
    platform: &V,
) -> Result<Vec<CpuInterruptController>> {
    let cpus = platform.find_cpus().ok_or(Error::InvalidArgs)?;
    let mut controllers = Vec::new();
    for cpu in cpus.children().filter(|node| is_cpu_node(*node)) {
        let hart_id = V::parse_hart_id(cpu)?;
        controllers.extend(cpu.children().filter_map(|node| {
            if node.name.split('@').next() != Some("interrupt-controller")
                || !is_compatible(node, "riscv,cpu-intc")
            {
                return None;
            }
            let phandle =
                u32_property(node, "phandle").or_else(|| u32_property(node, "linux,phandle"))?;
            Some(CpuInterruptController {
                phandle,
                hart_id,
                enabled: node_is_enabled(node),
            })
        }));
    }
    Ok(controllers)
}
