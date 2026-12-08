//! Read-only borrowed view over a validated boot device tree.

use alloc::vec::Vec;
use fdt::{Fdt, node::FdtNode};
use fdt_patch::{
    format::{Layout, Token},
    status_is_enabled,
};

use super::{decode_be_usize, decode_raw_reg_range, map_fdt_error};
use crate::{Error, Result, memory::RegRange};

/// A read-only borrowed view of the validated boot device tree.
///
/// Decodes enabled nodes and register ranges while checking that property
/// slices belong to this FDT buffer.
pub struct DeviceTreeView<'tree> {
    fdt: Fdt<'tree>,
    source: &'tree [u8],
}

type EnabledNodeVisitor<'a, 'view, 'tree> = &'a mut dyn FnMut(
    FdtNode<'view, 'tree>,
    Option<FdtNode<'view, 'tree>>,
    &[&'tree str],
) -> Result<()>;

impl<'tree> DeviceTreeView<'tree> {
    pub(super) fn new(fdt: Fdt<'tree>, source: &'tree [u8]) -> Self {
        Self { fdt, source }
    }

    /// Iterates over hardware IDs of enabled CPU nodes without allocating.
    pub(crate) fn hart_ids(&self) -> Result<impl Iterator<Item = Result<usize>> + '_> {
        let cpus = self.find_enabled_node("/cpus").ok_or(Error::InvalidParam)?;
        let cells = cpus
            .property("#address-cells")
            .and_then(|property| property.as_usize())
            .ok_or(Error::InvalidParam)?;
        if !(1..=2).contains(&cells) {
            return Err(Error::InvalidParam);
        }
        Ok(cpus
            .children()
            .filter(|node| {
                node.name.split('@').next() == Some("cpu") && Self::node_is_enabled(*node)
            })
            .map(Self::cpu_hart_id))
    }

    /// Returns whether a device-tree node is enabled (`status` absent, `"ok"`, or `"okay"`).
    pub fn node_is_enabled(node: FdtNode<'_, '_>) -> bool {
        status_is_enabled(node.property("status").map(|status| status.value))
    }

    /// Decodes the hardware ID (`reg`) of a `/cpus/cpu` node, including disabled nodes.
    pub fn cpu_hart_id(node: FdtNode<'_, '_>) -> Result<usize> {
        let reg = node.property("reg").ok_or(Error::InvalidParam)?.value;
        let register = node
            .raw_reg()
            .and_then(|mut registers| registers.next())
            .ok_or(Error::InvalidParam)?;
        if !matches!(register.address.len(), 4 | 8)
            || reg.len() != register.address.len()
            || !register.size.is_empty()
        {
            return Err(Error::InvalidParam);
        }
        decode_be_usize(register.address)
    }

    /// Resolves an absolute path or alias and returns it only when every node
    /// on the path is enabled.
    pub fn find_enabled_node(&self, path: &str) -> Option<FdtNode<'_, 'tree>> {
        let resolved_path = if path.starts_with('/') {
            path
        } else {
            let aliases = self.fdt.find_node("/aliases")?;
            if !Self::node_is_enabled(aliases) {
                return None;
            }
            aliases.property(path)?.as_str()?
        };

        let mut current = self.fdt.find_node("/")?;
        if !Self::node_is_enabled(current) {
            return None;
        }
        if resolved_path == "/" {
            return Some(current);
        }

        for name in resolved_path.strip_prefix('/')?.split('/') {
            if name.is_empty() {
                return None;
            }
            current = current.children().find(|child| {
                child.name == name
                    || (!name.contains('@') && child.name.split('@').next() == Some(name))
            })?;
            if !Self::node_is_enabled(current) {
                return None;
            }
        }
        Some(current)
    }

    /// Iterates over enabled nodes depth first without recursion.
    pub fn try_for_each_enabled_node<'view>(
        &'view self,
        mut visitor: impl FnMut(
            FdtNode<'view, 'tree>,
            Option<FdtNode<'view, 'tree>>,
            &[&'tree str],
        ) -> Result<()>,
    ) -> Result<()> {
        self.try_for_each_enabled_node_inner(&mut visitor)
    }

    fn try_for_each_enabled_node_inner<'view>(
        &'view self,
        visitor: EnabledNodeVisitor<'_, 'view, 'tree>,
    ) -> Result<()> {
        let mut cursor = Layout::parse(self.source).map_err(map_fdt_error)?.tokens();
        let mut nodes = self.fdt.all_nodes();
        let mut ancestors: Vec<FdtNode<'view, 'tree>> = Vec::new();
        let mut path: Vec<&'tree str> = Vec::new();
        let mut depth = 0usize;
        let mut disabled_depth: Option<usize> = None;

        while let Some((_, token)) = cursor.next_token().map_err(map_fdt_error)? {
            match token {
                Token::Nop | Token::Property { .. } => {}
                Token::BeginNode(raw_name) => {
                    let expected_name = if raw_name.is_empty() { "/" } else { raw_name };
                    let node = nodes.next().ok_or(Error::InvalidParam)?;
                    if node.name != expected_name {
                        return Err(Error::InvalidParam);
                    }
                    if disabled_depth.is_none() {
                        if Self::node_is_enabled(node) {
                            let parent = ancestors.last().copied();
                            path.push(node.name);
                            visitor(node, parent, path.as_slice())?;
                            ancestors.push(node);
                        } else {
                            disabled_depth = Some(depth);
                        }
                    }
                    depth = depth.checked_add(1).ok_or(Error::InvalidParam)?;
                }
                Token::EndNode => {
                    depth = depth.checked_sub(1).ok_or(Error::InvalidParam)?;
                    if disabled_depth == Some(depth) {
                        disabled_depth = None;
                    } else if disabled_depth.is_none() {
                        ancestors.pop();
                        path.pop();
                    }
                }
                Token::End => break,
            }
        }
        if depth != 0 || disabled_depth.is_some() {
            return Err(Error::InvalidParam);
        }
        Ok(())
    }

    /// Returns the root node for read-only platform discovery.
    pub fn root(&self) -> FdtNode<'_, 'tree> {
        self.fdt
            .find_node("/")
            .expect("a validated FDT always contains its root node")
    }

    /// Returns all validated register windows of an enabled node.
    pub fn regs(&self, node: FdtNode<'_, 'tree>) -> Result<Vec<RegRange>> {
        let ranges = self.registers(node)?.collect::<Result<Vec<_>>>()?;
        if ranges.is_empty() {
            return Err(Error::InvalidParam);
        }
        Ok(ranges)
    }

    fn registers(
        &self,
        node: FdtNode<'_, 'tree>,
    ) -> Result<impl Iterator<Item = Result<RegRange>> + 'tree> {
        if !Self::node_is_enabled(node) {
            return Err(Error::InvalidParam);
        }
        let _ = self
            .property_bytes(node, "reg")?
            .ok_or(Error::InvalidParam)?;
        let registers = node.raw_reg().ok_or(Error::InvalidParam)?.map(|register| {
            decode_raw_reg_range(register.address, register.size).map(RegRange::new)
        });
        Ok(registers)
    }

    /// Returns the `reg` entry named by the node's `reg-names` property.
    pub fn reg_by_name(&self, node: FdtNode<'_, 'tree>, name: &str) -> Result<Option<RegRange>> {
        if !Self::node_is_enabled(node) {
            return Ok(None);
        }
        let Some(names) = self.property_bytes(node, "reg-names")? else {
            return Ok(None);
        };
        if !names.ends_with(&[0]) {
            return Err(Error::InvalidParam);
        }
        let Some(index) = names
            .split(|byte| *byte == 0)
            .position(|entry| !entry.is_empty() && entry == name.as_bytes())
        else {
            return Ok(None);
        };
        let registers = self.regs(node)?;
        registers
            .get(index)
            .copied()
            .ok_or(Error::InvalidParam)
            .map(Some)
    }

    /// Returns the first validated register window of an enabled node.
    pub fn reg(&self, node: FdtNode<'_, 'tree>) -> Result<RegRange> {
        self.registers(node)?.next().ok_or(Error::InvalidParam)?
    }

    /// Returns the validated byte slice of `name` on `node`, if present.
    pub(crate) fn property_bytes(
        &self,
        node: FdtNode<'_, 'tree>,
        name: &str,
    ) -> Result<Option<&'tree [u8]>> {
        let Some(property) = node.property(name) else {
            return Ok(None);
        };
        self.check_property_storage(property.value)?;
        Ok(Some(property.value))
    }

    fn check_property_storage(&self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Err(Error::InvalidParam);
        }
        let tree = self.source.as_ptr_range();
        let property = bytes.as_ptr_range();
        if tree.start <= property.start && property.end <= tree.end {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
}
