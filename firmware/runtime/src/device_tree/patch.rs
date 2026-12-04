//! Checked binary-FDT rewriting for the next-stage platform description.
//!
//! Header, token, and string-table manipulation is private to Runtime. The
//! module uses only safe Rust and rejects malformed input. The binary layout
//! follows Devicetree Specification v0.4, section 5.2:
//! <https://github.com/devicetree-org/devicetree-specification/releases/tag/v0.4>.

#![forbid(unsafe_code)]

use alloc::{format, vec::Vec};
use core::mem::size_of;

use crate::{Error, Result};

/// A static physical-memory reservation to expose to the next stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Reservation {
    address: u64,
    size: u64,
}

impl Reservation {
    /// Creates a non-empty reservation.
    pub(super) const fn new(address: u64, size: u64) -> Option<Self> {
        if size == 0 {
            None
        } else {
            Some(Self { address, size })
        }
    }

    /// Returns the reservation start address.
    const fn address(self) -> u64 {
        self.address
    }

    /// Returns the reservation size in bytes.
    const fn size(self) -> u64 {
        self.size
    }
}

pub(super) mod format;
mod plan;
mod writer;

use format::Layout;
use plan::EditPlan;

/// Validates the DTB and creates a parser view only if its structure contains NOPs.
pub(super) fn parser_copy_if_needed(source: &[u8]) -> Result<Option<Vec<u8>>> {
    let layout = Layout::parse(source)?;
    plan::validate_structure(layout.structure, layout.strings)?
        .map(|structure| writer::rebuild(&layout, &structure, layout.strings))
        .transpose()
}

/// Records the destination capacity in a prepared DTB without resizing it.
///
/// The caller must copy the prepared bytes and initialize the remaining
/// destination storage before exposing the DTB with its enlarged `totalsize`.
pub(super) fn set_total_size(output: &mut [u8], capacity: usize) -> Result<()> {
    if output.len() < format::HEADER_SIZE {
        return Err(Error::InvalidArgs);
    }
    if output.len() > capacity {
        return Err(Error::NotEnoughResources);
    }
    writer::write_header_field(output, format::TOTAL_SIZE_OFFSET, capacity)
}

/// Returns a validated DTB with the requested next-stage edits.
///
/// The edits are applied to `source` in place. They grow the buffer, so spare
/// capacity in `source` avoids a reallocation.
pub(super) fn prepare_next_stage(
    mut source: Vec<u8>,
    firmware_reservation: Option<Reservation>,
    hidden_node_paths: &[&str],
) -> Result<Vec<u8>> {
    if hidden_node_paths
        .iter()
        .any(|path| !path.starts_with('/') || *path == "/" || path.as_bytes().contains(&0))
    {
        return Err(Error::InvalidArgs);
    }

    let layout = Layout::parse(&source)?;
    let reservation_name =
        firmware_reservation.map(|reservation| format!("mmode_resv1@{:x}", reservation.address()));
    let edits = plan::plan_edits(
        layout.structure,
        layout.strings,
        hidden_node_paths,
        reservation_name.as_deref(),
    )?;
    let reservation = match (firmware_reservation, reservation_name.as_deref()) {
        (Some(reservation), Some(name)) => Some(firmware_reservation_edit(
            &layout,
            &edits,
            reservation,
            name,
        )?),
        _ => None,
    };
    let structure_offset = layout.structure_offset;
    let structure_end = structure_offset + layout.structure.len();
    let strings_offset = layout.strings_offset;
    let total_size = layout.total_size;
    source.truncate(total_size);
    nop_nodes(
        &mut source[structure_offset..structure_end],
        &edits.hidden_nodes,
    )?;
    let Some((offset, insertion, strings)) = reservation else {
        return Ok(source);
    };

    // The insertion moves the rest of the tree right. The string table that
    // follows replaces the moved one and extends it.
    let at = structure_offset + offset;
    let strings_start = strings_offset + insertion.len();
    let new_size = strings_start
        .checked_add(strings.len())
        .ok_or(Error::Overflow)?
        .next_multiple_of(4)
        .max(
            total_size
                .checked_add(insertion.len())
                .ok_or(Error::Overflow)?,
        );
    source.resize(new_size, 0);
    source.copy_within(at..total_size, at + insertion.len());
    source[at..at + insertion.len()].copy_from_slice(&insertion);
    source[strings_start..strings_start + strings.len()].copy_from_slice(&strings);
    writer::write_header_field(&mut source, format::TOTAL_SIZE_OFFSET, new_size)?;
    writer::write_header_field(&mut source, format::STRINGS_OFFSET_OFFSET, strings_start)?;
    writer::write_header_field(&mut source, format::STRINGS_SIZE_OFFSET, strings.len())?;
    writer::write_header_field(
        &mut source,
        format::STRUCTURE_SIZE_OFFSET,
        structure_end - structure_offset + insertion.len(),
    )?;
    Ok(source)
}

/// Builds the firmware reservation as a `no-map` child of `/reserved-memory`.
///
/// Returns the offset of the insertion point in the structure block, the
/// tokens to insert, and the extended string table.
fn firmware_reservation_edit(
    layout: &Layout<'_>,
    edits: &EditPlan,
    reservation: Reservation,
    child_name: &str,
) -> Result<(usize, Vec<u8>, Vec<u8>)> {
    if let Some(reserved) = edits.reserved_memory.as_ref()
        && (!reserved.accepts_firmware_child
            || reserved.cells != edits.root_cells
            || edits.reservation_exists)
    {
        return Err(Error::InvalidArgs);
    }
    let cells = edits
        .reserved_memory
        .as_ref()
        .map(|node| node.cells)
        .unwrap_or(edits.root_cells);
    plan::validate_cell_widths(cells)?;

    let mut strings = layout.strings.to_vec();
    let address_cells_name = writer::append_string(&mut strings, "#address-cells")?;
    let size_cells_name = writer::append_string(&mut strings, "#size-cells")?;
    let ranges_name = writer::append_string(&mut strings, "ranges")?;
    let reg_name = writer::append_string(&mut strings, "reg")?;
    let no_map_name = writer::append_string(&mut strings, "no-map")?;

    let mut child = Vec::new();
    writer::push_begin_node(&mut child, child_name)?;
    let mut encoded_range = Vec::new();
    writer::push_cells(
        &mut encoded_range,
        reservation.address(),
        cells.address_cells,
    )?;
    writer::push_cells(&mut encoded_range, reservation.size(), cells.size_cells)?;
    writer::push_property(&mut child, reg_name, &encoded_range)?;
    writer::push_property(&mut child, no_map_name, &[])?;
    writer::push_u32(&mut child, format::END_NODE);

    let (insertion_offset, insertion) = if let Some(reserved) = edits.reserved_memory.as_ref() {
        (reserved.end, child)
    } else {
        let mut parent = Vec::new();
        writer::push_begin_node(&mut parent, "reserved-memory")?;
        writer::push_property(
            &mut parent,
            address_cells_name,
            &cells.address_cells.to_be_bytes(),
        )?;
        writer::push_property(
            &mut parent,
            size_cells_name,
            &cells.size_cells.to_be_bytes(),
        )?;
        writer::push_property(&mut parent, ranges_name, &[])?;
        parent.extend_from_slice(&child);
        writer::push_u32(&mut parent, format::END_NODE);
        (edits.root_end, parent)
    };

    Ok((insertion_offset, insertion, strings))
}

fn nop_nodes(structure: &mut [u8], spans: &[core::ops::Range<usize>]) -> Result<()> {
    for span in spans {
        for word in structure
            .get_mut(span.clone())
            .ok_or(Error::InvalidArgs)?
            .chunks_exact_mut(size_of::<u32>())
        {
            word.copy_from_slice(&format::NOP.to_be_bytes());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
