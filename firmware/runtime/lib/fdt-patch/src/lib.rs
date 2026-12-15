//! Checked binary-FDT validation and rewriting for the next-stage platform description.
//!
//! Header, token, and string-table manipulation uses only safe Rust and rejects
//! malformed input. The binary layout follows Devicetree Specification v0.4,
//! section 5.2: <https://github.com/devicetree-org/devicetree-specification/releases/tag/v0.4>.

#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

use alloc::{format, vec::Vec};
use core::{fmt, mem::size_of};

pub mod format;
mod plan;
mod writer;

use format::{Header, Layout, u32_to_usize};
use plan::EditPlan;
use writer::{StringTableAppend, StructureWriter};

/// An error returned while validating or patching a binary DTB.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// The DTB binary or requested edit path is malformed or unsupported.
    InvalidFdt,
    /// Size or offset arithmetic overflowed the representable range.
    Overflow,
    /// The destination buffer is too small to hold the DTB.
    BufferTooSmall,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidFdt => "invalid or unsupported device-tree blob",
            Self::Overflow => "device-tree size or offset overflow",
            Self::BufferTooSmall => "destination buffer is too small for device-tree blob",
        })
    }
}

impl core::error::Error for Error {}

/// Result type returned by DTB validation and patching operations.
pub type Result<T, E = Error> = core::result::Result<T, E>;

/// Physical address and byte length of a firmware reservation to record in `/reserved-memory`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reservation {
    /// Starting physical address of the reserved region.
    pub start: u64,
    /// Non-zero length of the reserved region in bytes.
    pub size: u64,
}

impl Reservation {
    /// Creates a reservation descriptor from a starting physical address and byte length.
    pub const fn new(start: u64, size: u64) -> Self {
        Self { start, size }
    }
}

/// Returns whether a raw DTB `status` property value represents an enabled node.
///
/// Absence of the property defaults to enabled; `"ok"` and `"okay"` (with or
/// without a trailing NUL byte) are enabled, and any other value is disabled.
pub fn status_is_enabled(status: Option<&[u8]>) -> bool {
    let Some(status) = status else {
        return true;
    };
    matches!(status.strip_suffix(&[0]).unwrap_or(status), b"ok" | b"okay")
}

/// Validates the DTB and creates a compact parser copy only if its structure contains `FDT_NOP` tokens.
pub fn parser_copy_if_needed(source: &[u8]) -> Result<Option<Vec<u8>>> {
    let layout = Layout::parse(source)?;
    plan::validate_structure(layout.structure, layout.strings)?
        .map(|structure| layout.rebuild(&structure, layout.strings))
        .transpose()
}

/// Records the destination capacity in a prepared DTB header without resizing the slice.
///
/// The caller must copy the prepared bytes and initialize the remaining
/// destination storage before exposing the DTB with its enlarged `totalsize`.
pub fn set_total_size(output: &mut [u8], capacity: usize) -> Result<()> {
    let mut header = Header::parse(output)?;
    if output.len() > capacity {
        return Err(Error::BufferTooSmall);
    }
    header.total_size = u32::try_from(capacity).map_err(|_| Error::Overflow)?;
    header.write_to(output)
}

/// Edits a validated, owned DTB buffer in place with the requested next-stage edits.
pub fn prepare_next_stage(
    mut buffer: Vec<u8>,
    firmware_reservation: Option<Reservation>,
    hidden_node_paths: &[&str],
) -> Result<Vec<u8>> {
    if hidden_node_paths
        .iter()
        .any(|path| !path.starts_with('/') || *path == "/" || path.as_bytes().contains(&0))
    {
        return Err(Error::InvalidFdt);
    }

    let reservation = firmware_reservation.map(|range| {
        let name = format!("mmode_resv1@{:x}", range.start);
        (range, name)
    });
    let (mut header, edits) = {
        let layout = Layout::parse(&buffer)?;
        let edits = plan::plan_edits(
            layout.structure,
            layout.strings,
            hidden_node_paths,
            reservation.as_ref().map(|(_, name)| name.as_str()),
        )?;
        (layout.header, edits)
    };

    let total_size = u32_to_usize(header.total_size)?;
    let struct_offset = u32_to_usize(header.struct_offset)?;
    let struct_len = u32_to_usize(header.struct_size)?;
    let strings_offset = u32_to_usize(header.strings_offset)?;
    let strings_len = u32_to_usize(header.strings_size)?;

    let built_reservation = reservation
        .as_ref()
        .map(|(range, name)| build_firmware_reservation(&edits, strings_len, *range, name))
        .transpose()?;

    let struct_end = struct_offset
        .checked_add(struct_len)
        .ok_or(Error::Overflow)?;
    nop_nodes(
        buffer
            .get_mut(struct_offset..struct_end)
            .ok_or(Error::InvalidFdt)?,
        &edits.hidden_nodes,
    )?;

    let Some((insertion_offset, insertion, extra_strings)) = built_reservation else {
        buffer.truncate(total_size);
        return Ok(buffer);
    };

    let delta = insertion.len();
    let insert_pos = struct_offset
        .checked_add(insertion_offset)
        .ok_or(Error::Overflow)?;
    let old_strings_end = strings_offset
        .checked_add(strings_len)
        .ok_or(Error::Overflow)?;
    let new_struct_len = struct_len.checked_add(delta).ok_or(Error::Overflow)?;
    let new_strings_offset = strings_offset.checked_add(delta).ok_or(Error::Overflow)?;
    let new_strings_len = strings_len
        .checked_add(extra_strings.len())
        .ok_or(Error::Overflow)?;
    let new_strings_end = new_strings_offset
        .checked_add(new_strings_len)
        .ok_or(Error::Overflow)?;
    let new_total_size = new_strings_end
        .checked_next_multiple_of(4)
        .ok_or(Error::Overflow)?;
    let extra_start = new_strings_offset
        .checked_add(strings_len)
        .ok_or(Error::Overflow)?;

    header.total_size = u32::try_from(new_total_size).map_err(|_| Error::Overflow)?;
    header.strings_offset = u32::try_from(new_strings_offset).map_err(|_| Error::Overflow)?;
    header.strings_size = u32::try_from(new_strings_len).map_err(|_| Error::Overflow)?;
    header.struct_size = u32::try_from(new_struct_len).map_err(|_| Error::Overflow)?;

    buffer.truncate(old_strings_end);
    buffer.resize(new_total_size, 0);
    buffer.copy_within(insert_pos..old_strings_end, insert_pos + delta);
    buffer[insert_pos..insert_pos + delta].copy_from_slice(&insertion);
    buffer[extra_start..extra_start + extra_strings.len()].copy_from_slice(&extra_strings);
    buffer[new_strings_end..new_total_size].fill(0);
    header.write_to(&mut buffer)?;
    Ok(buffer)
}

fn build_firmware_reservation(
    edits: &EditPlan,
    strings_len: usize,
    reservation: Reservation,
    child_name: &str,
) -> Result<(usize, Vec<u8>, Vec<u8>)> {
    if let Some(reserved) = edits.reserved_memory.as_ref()
        && (!reserved.accepts_firmware_child
            || reserved.cells != edits.root_cells
            || edits.reservation_exists)
    {
        return Err(Error::InvalidFdt);
    }
    let cells = edits
        .reserved_memory
        .as_ref()
        .map(|node| node.cells)
        .unwrap_or(edits.root_cells);
    if !(1..=2).contains(&cells.address_cells) || !(1..=2).contains(&cells.size_cells) {
        return Err(Error::InvalidFdt);
    }

    let mut extra_strings = StringTableAppend::new(strings_len);
    let reg_name = extra_strings.append("reg")?;
    let no_map_name = extra_strings.append("no-map")?;

    let mut encoded_range = Vec::new();
    writer::encode_cells(&mut encoded_range, reservation.start, cells.address_cells)?;
    writer::encode_cells(&mut encoded_range, reservation.size, cells.size_cells)?;

    let mut child = StructureWriter::new();
    child.begin_node(child_name)?;
    child.property(reg_name, &encoded_range)?;
    child.property(no_map_name, &[])?;
    child.end_node();

    let (insertion_offset, insertion) = if let Some(reserved) = edits.reserved_memory.as_ref() {
        (reserved.end, child.into_bytes())
    } else {
        let address_cells_name = extra_strings.append("#address-cells")?;
        let size_cells_name = extra_strings.append("#size-cells")?;
        let ranges_name = extra_strings.append("ranges")?;

        let mut parent = StructureWriter::new();
        parent.begin_node("reserved-memory")?;
        parent.property(address_cells_name, &cells.address_cells.to_be_bytes())?;
        parent.property(size_cells_name, &cells.size_cells.to_be_bytes())?;
        parent.property(ranges_name, &[])?;
        parent.append_subtree(&child);
        parent.end_node();
        (edits.root_child_offset, parent.into_bytes())
    };

    Ok((insertion_offset, insertion, extra_strings.into_bytes()))
}

fn nop_nodes(structure: &mut [u8], spans: &[core::ops::Range<usize>]) -> Result<()> {
    for span in spans {
        for word in structure
            .get_mut(span.clone())
            .ok_or(Error::InvalidFdt)?
            .chunks_exact_mut(size_of::<u32>())
        {
            word.copy_from_slice(&format::NOP.to_be_bytes());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
