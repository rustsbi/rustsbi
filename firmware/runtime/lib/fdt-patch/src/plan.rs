//! One-pass validation and planning of next-stage DTB edits.

use alloc::{string::String, vec::Vec};
use core::{mem::size_of, ops::Range};

use crate::format::{
    DEFAULT_ADDRESS_CELLS, DEFAULT_SIZE_CELLS, NOP, StructureCursor, Token, string_at,
};
use crate::{Error, Result, status_is_enabled};

/// Number of 32-bit cells used for an address and a size in a `reg` tuple.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct CellCounts {
    pub(crate) address_cells: u32,
    pub(crate) size_cells: u32,
}

/// Maximum nesting depth accepted by the `fdt` traversal used by Runtime.
// `fdt 0.1.5` stores the parent nodes of `Fdt::all_nodes` in a fixed
// `[&[u8]; 64]` array and indexes it with the one-based nesting depth. Keep
// validated input below that parser limit before any runtime code traverses it.
pub(crate) const MAX_FDT_DEPTH: usize = 63;

#[derive(Clone, Copy)]
struct ValidationNode {
    address_cells: Option<u32>,
    size_cells: Option<u32>,
    has_child: bool,
}

impl ValidationNode {
    const fn new() -> Self {
        Self {
            address_cells: None,
            size_cells: None,
            has_child: false,
        }
    }

    fn cells(self) -> CellCounts {
        CellCounts {
            address_cells: self.address_cells.unwrap_or(DEFAULT_ADDRESS_CELLS),
            size_cells: self.size_cells.unwrap_or(DEFAULT_SIZE_CELLS),
        }
    }

    fn record_property(&mut self, name: &str, value: &[u8], parent: CellCounts) -> Result<()> {
        let slot = match name {
            "#address-cells" => &mut self.address_cells,
            "#size-cells" => &mut self.size_cells,
            "reg" => return validate_reg_length(value, parent),
            _ => return Ok(()),
        };
        let value = single_cell(value)?;
        // A node may declare each cell count at most once; a duplicate would
        // leave the effective count ambiguous.
        if slot.replace(value).is_some() {
            return Err(Error::InvalidFdt);
        }
        Ok(())
    }
}

/// Offsets and format facts needed by the two supported next-stage edits.
pub(crate) struct EditPlan {
    pub(crate) root_child_offset: usize,
    pub(crate) root_cells: CellCounts,
    pub(crate) reserved_memory: Option<ReservedMemory>,
    pub(crate) reservation_exists: bool,
    pub(crate) hidden_nodes: Vec<Range<usize>>,
}

pub(crate) struct ReservedMemory {
    pub(crate) end: usize,
    pub(crate) cells: CellCounts,
    pub(crate) accepts_firmware_child: bool,
}

struct OpenNode {
    start: usize,
    previous_path_length: usize,
    hide: bool,
    is_root: bool,
    is_reserved_memory: bool,
    is_reservation: bool,
    address_cells: Option<u32>,
    size_cells: Option<u32>,
    enabled: bool,
    empty_ranges: bool,
}

struct EditPlanner {
    stack: Vec<OpenNode>,
    path: String,
    root_child_offset: Option<usize>,
    root_cells: Option<CellCounts>,
    reserved_memory: Option<ReservedMemory>,
    reservation_exists: bool,
    hidden_nodes: Vec<Range<usize>>,
}

impl OpenNode {
    fn record_property(&mut self, name: &str, value: &[u8]) -> Result<()> {
        match name {
            "#address-cells" => self.address_cells = Some(single_cell(value)?),
            "#size-cells" => self.size_cells = Some(single_cell(value)?),
            "ranges" if self.is_reserved_memory => self.empty_ranges = value.is_empty(),
            "status" if self.is_reserved_memory => {
                self.enabled = status_is_enabled(Some(value));
            }
            _ => {}
        }
        Ok(())
    }

    fn cells(&self) -> CellCounts {
        CellCounts {
            address_cells: self.address_cells.unwrap_or(DEFAULT_ADDRESS_CELLS),
            size_cells: self.size_cells.unwrap_or(DEFAULT_SIZE_CELLS),
        }
    }
}

impl EditPlanner {
    fn new() -> Self {
        Self {
            stack: Vec::new(),
            path: String::new(),
            root_child_offset: None,
            root_cells: None,
            reserved_memory: None,
            reservation_exists: false,
            hidden_nodes: Vec::new(),
        }
    }

    fn begin_node(
        &mut self,
        start: usize,
        name: &str,
        hidden_node_paths: &[&str],
        reservation_name: Option<&str>,
    ) -> Result<()> {
        if self.root_cells.is_some() {
            return Err(Error::InvalidFdt);
        }
        let is_root = self.stack.is_empty();
        if is_root && !name.is_empty() {
            return Err(Error::InvalidFdt);
        }

        let previous_path_length = self.path.len();
        if is_root {
            self.path.push('/');
        } else {
            if self.path.len() > 1 {
                self.path.push('/');
            }
            self.path.push_str(name);
        }
        let is_root_child = self.stack.len() == 1;
        if is_root_child {
            // Let early /reserved-memory lookups skip the other subtrees.
            self.root_child_offset.get_or_insert(start);
        }
        let is_reserved_memory = is_root_child && name.split('@').next() == Some("reserved-memory");
        let is_reservation = self
            .stack
            .last()
            .is_some_and(|parent| parent.is_reserved_memory && !parent.hide)
            && reservation_name == Some(name);
        self.stack.push(OpenNode {
            start,
            previous_path_length,
            hide: hidden_node_paths.contains(&self.path.as_str()),
            is_root,
            is_reserved_memory,
            is_reservation,
            address_cells: None,
            size_cells: None,
            enabled: true,
            empty_ranges: false,
        });
        Ok(())
    }

    fn record_property(&mut self, name: &str, value: &[u8]) -> Result<()> {
        self.stack
            .last_mut()
            .ok_or(Error::InvalidFdt)?
            .record_property(name, value)
    }

    fn end_node(&mut self, token_offset: usize, end: usize) -> Result<()> {
        let node = self.stack.pop().ok_or(Error::InvalidFdt)?;
        let cells = node.cells();
        if node.is_reserved_memory
            && !node.hide
            && self
                .reserved_memory
                .replace(ReservedMemory {
                    end: token_offset,
                    cells,
                    accepts_firmware_child: node.enabled
                        && node.address_cells.is_some()
                        && node.size_cells.is_some()
                        && node.empty_ranges,
                })
                .is_some()
        {
            return Err(Error::InvalidFdt);
        }
        self.reservation_exists |= node.is_reservation;
        if node.hide {
            self.hidden_nodes.push(node.start..end);
        }
        self.path.truncate(node.previous_path_length);
        if node.is_root {
            if !self.stack.is_empty() {
                return Err(Error::InvalidFdt);
            }
            self.root_child_offset.get_or_insert(token_offset);
            self.root_cells = Some(cells);
        }
        Ok(())
    }

    fn finish(self) -> Result<EditPlan> {
        if !self.stack.is_empty() {
            return Err(Error::InvalidFdt);
        }
        Ok(EditPlan {
            root_child_offset: self.root_child_offset.ok_or(Error::InvalidFdt)?,
            root_cells: self.root_cells.ok_or(Error::InvalidFdt)?,
            reserved_memory: self.reserved_memory,
            reservation_exists: self.reservation_exists,
            hidden_nodes: self.hidden_nodes,
        })
    }
}

fn single_cell(value: &[u8]) -> Result<u32> {
    let bytes: [u8; 4] = value.try_into().map_err(|_| Error::InvalidFdt)?;
    Ok(u32::from_be_bytes(bytes))
}

/// Returns a compact structure when NOPs precede the end token. The fdt 0.1
/// node iterators can stop early at a NOP between properties or siblings.
pub(crate) fn validate_structure(structure: &[u8], strings: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut cursor = StructureCursor::new(structure);
    let mut compact = None;
    let mut run_start = 0;
    let mut depth = 0usize;
    let mut root_seen = false;
    let mut nodes = [ValidationNode::new(); MAX_FDT_DEPTH];

    while let Some((token_offset, token)) = cursor.next_token()? {
        match token {
            Token::BeginNode(name) => {
                if depth == 0 {
                    if root_seen || !name.is_empty() {
                        return Err(Error::InvalidFdt);
                    }
                    root_seen = true;
                } else {
                    nodes[depth - 1].has_child = true;
                }
                if depth >= MAX_FDT_DEPTH {
                    return Err(Error::InvalidFdt);
                }
                nodes[depth] = ValidationNode::new();
                depth += 1;
            }
            Token::Property { name_offset, value } => {
                if depth == 0 || nodes[depth - 1].has_child {
                    return Err(Error::InvalidFdt);
                }
                let name = string_at(strings, name_offset)?;
                let parent_cells = if depth == 1 {
                    CellCounts {
                        address_cells: DEFAULT_ADDRESS_CELLS,
                        size_cells: DEFAULT_SIZE_CELLS,
                    }
                } else {
                    nodes[depth - 2].cells()
                };
                nodes[depth - 1].record_property(name, value, parent_cells)?;
            }
            Token::EndNode => {
                depth = depth.checked_sub(1).ok_or(Error::InvalidFdt)?;
            }
            Token::Nop => {
                compact
                    .get_or_insert_with(Vec::new)
                    .extend_from_slice(&structure[run_start..token_offset]);
                run_start = cursor.offset();
            }
            Token::End => {
                if !root_seen || depth != 0 {
                    return Err(Error::InvalidFdt);
                }
                validate_trailing_nops(cursor.remaining())?;
                if let Some(bytes) = &mut compact {
                    bytes.extend_from_slice(&structure[run_start..cursor.offset()]);
                }
                return Ok(compact);
            }
        }
    }
    Err(Error::InvalidFdt)
}

fn validate_trailing_nops(bytes: &[u8]) -> Result<()> {
    let mut words = bytes.chunks_exact(size_of::<u32>());
    if words.any(|word| word != NOP.to_be_bytes()) || !words.remainder().is_empty() {
        return Err(Error::InvalidFdt);
    }
    Ok(())
}

fn validate_reg_length(value: &[u8], cells: CellCounts) -> Result<()> {
    let tuple_cells = cells
        .address_cells
        .checked_add(cells.size_cells)
        .ok_or(Error::Overflow)?;
    let tuple_bytes = usize::try_from(tuple_cells)
        .map_err(|_| Error::Overflow)?
        .checked_mul(size_of::<u32>())
        .ok_or(Error::Overflow)?;
    if tuple_bytes == 0 || !value.len().is_multiple_of(tuple_bytes) {
        return Err(Error::InvalidFdt);
    }
    Ok(())
}

/// Validates the structure block once while collecting the complete edit plan.
pub(crate) fn plan_edits(
    structure: &[u8],
    strings: &[u8],
    hidden_node_paths: &[&str],
    reservation_name: Option<&str>,
) -> Result<EditPlan> {
    let mut cursor = StructureCursor::new(structure);
    let mut planner = EditPlanner::new();

    while let Some((token_offset, token)) = cursor.next_token()? {
        match token {
            Token::BeginNode(name) => {
                planner.begin_node(token_offset, name, hidden_node_paths, reservation_name)?;
            }
            Token::Property { name_offset, value } => {
                let property_name = string_at(strings, name_offset)?;
                planner.record_property(property_name, value)?;
            }
            Token::EndNode => planner.end_node(token_offset, cursor.offset())?,
            Token::Nop => {}
            Token::End => {
                validate_trailing_nops(cursor.remaining())?;
                return planner.finish();
            }
        }
    }
    Err(Error::InvalidFdt)
}
