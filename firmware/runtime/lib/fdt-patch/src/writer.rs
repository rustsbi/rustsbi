//! DTB token, string-table, and header emission.
//!
//! The emitted layout follows Devicetree Specification v0.4, section 5.2:
//! <https://github.com/devicetree-org/devicetree-specification/releases/tag/v0.4>.

use alloc::vec::Vec;

use crate::format::{BEGIN_NODE, END_NODE, HEADER_SIZE, Header, Layout, PROPERTY};
use crate::{Error, Result};

/// Appends aligned DTB structure tokens into an owned byte buffer.
pub(crate) struct StructureWriter(Vec<u8>);

impl StructureWriter {
    pub(crate) fn new() -> Self {
        Self(Vec::new())
    }

    pub(crate) fn begin_node(&mut self, name: &str) -> Result<()> {
        if name.as_bytes().contains(&0) {
            return Err(Error::InvalidFdt);
        }
        self.push_u32(BEGIN_NODE);
        self.0.extend_from_slice(name.as_bytes());
        self.0.push(0);
        pad_to(&mut self.0, 4);
        Ok(())
    }

    pub(crate) fn property(&mut self, name_offset: u32, value: &[u8]) -> Result<()> {
        self.push_u32(PROPERTY);
        self.push_u32(u32::try_from(value.len()).map_err(|_| Error::Overflow)?);
        self.push_u32(name_offset);
        self.0.extend_from_slice(value);
        pad_to(&mut self.0, 4);
        Ok(())
    }

    pub(crate) fn end_node(&mut self) {
        self.push_u32(END_NODE);
    }

    #[cfg(test)]
    pub(crate) fn end(&mut self) {
        self.push_u32(crate::format::END);
    }

    pub(crate) fn append_subtree(&mut self, child: &Self) {
        self.0.extend_from_slice(&child.0);
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    fn push_u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }
}

/// Appends NUL-terminated property names to an existing DTB string table.
pub(crate) struct StringTableAppend {
    base_offset: usize,
    bytes: Vec<u8>,
}

impl StringTableAppend {
    pub(crate) fn new(base_offset: usize) -> Self {
        Self {
            base_offset,
            bytes: Vec::new(),
        }
    }

    pub(crate) fn append(&mut self, name: &str) -> Result<u32> {
        let offset = self
            .base_offset
            .checked_add(self.bytes.len())
            .ok_or(Error::Overflow)?;
        let offset = u32::try_from(offset).map_err(|_| Error::Overflow)?;
        self.bytes.extend_from_slice(name.as_bytes());
        self.bytes.push(0);
        Ok(offset)
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

impl Layout<'_> {
    /// Reassembles a DTB with a replacement structure and string table while
    /// preserving the original header metadata and memory reservation block.
    pub(crate) fn rebuild(&self, structure: &[u8], strings: &[u8]) -> Result<Vec<u8>> {
        let rsv_offset = HEADER_SIZE
            .checked_next_multiple_of(8)
            .ok_or(Error::Overflow)?;
        let struct_offset = rsv_offset
            .checked_add(self.reservations.len())
            .and_then(|end| end.checked_next_multiple_of(4))
            .ok_or(Error::Overflow)?;
        let strings_offset = struct_offset
            .checked_add(structure.len())
            .ok_or(Error::Overflow)?;
        let total_size = strings_offset
            .checked_add(strings.len())
            .and_then(|end| end.checked_next_multiple_of(4))
            .ok_or(Error::Overflow)?;

        let header = Header {
            total_size: u32::try_from(total_size).map_err(|_| Error::Overflow)?,
            struct_offset: u32::try_from(struct_offset).map_err(|_| Error::Overflow)?,
            strings_offset: u32::try_from(strings_offset).map_err(|_| Error::Overflow)?,
            mem_rsvmap_offset: u32::try_from(rsv_offset).map_err(|_| Error::Overflow)?,
            strings_size: u32::try_from(strings.len()).map_err(|_| Error::Overflow)?,
            struct_size: u32::try_from(structure.len()).map_err(|_| Error::Overflow)?,
            ..self.header
        };

        let mut output = Vec::with_capacity(total_size);
        output.resize(HEADER_SIZE, 0);
        header.write_to(&mut output)?;
        pad_to(&mut output, 8);
        output.extend_from_slice(self.reservations);
        pad_to(&mut output, 4);
        output.extend_from_slice(structure);
        output.extend_from_slice(strings);
        pad_to(&mut output, 4);
        debug_assert_eq!(output.len(), total_size);
        Ok(output)
    }
}

pub(crate) fn encode_cells(output: &mut Vec<u8>, value: u64, count: u32) -> Result<()> {
    match count {
        1 => {
            let value = u32::try_from(value).map_err(|_| Error::Overflow)?;
            output.extend_from_slice(&value.to_be_bytes());
        }
        2 => {
            output.extend_from_slice(&((value >> 32) as u32).to_be_bytes());
            output.extend_from_slice(&(value as u32).to_be_bytes());
        }
        _ => return Err(Error::InvalidFdt),
    }
    Ok(())
}

pub(crate) fn pad_to(output: &mut Vec<u8>, alignment: usize) {
    output.resize(output.len().next_multiple_of(alignment), 0);
}
