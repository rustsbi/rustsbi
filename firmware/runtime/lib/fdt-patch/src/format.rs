//! Checked access to the version-17 DTB binary format.
//!
//! The header and structure layout follow the Devicetree Specification v0.4,
//! section 5.2: <https://github.com/devicetree-org/devicetree-specification/releases/tag/v0.4>.

use core::{ffi::CStr, mem::size_of};

use crate::{Error, Result};

/// DTB header magic value (`0xd00dfeed`).
pub const MAGIC: u32 = 0xd00d_feed;
/// Byte length of the version-17 DTB header (`10 * u32`).
pub const HEADER_SIZE: usize = 10 * size_of::<u32>();
/// Byte length of one memory-reservation block entry (`address`, `size`).
pub const RESERVATION_ENTRY_SIZE: usize = 2 * size_of::<u64>();
/// The DTB header version currently accepted by this crate.
// FIXME: Add version-aware parsing or normalization for older supported FDT
// header versions before widening this contract.
pub const SUPPORTED_VERSION: u32 = 17;

pub(crate) const BEGIN_NODE: u32 = 1;
pub(crate) const END_NODE: u32 = 2;
pub(crate) const PROPERTY: u32 = 3;
pub(crate) const NOP: u32 = 4;
pub(crate) const END: u32 = 9;

pub(crate) const DEFAULT_ADDRESS_CELLS: u32 = 2;
pub(crate) const DEFAULT_SIZE_CELLS: u32 = 1;

/// Decoded 40-byte version-17 DTB header (`struct fdt_header`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Header {
    /// Magic word (`0xd00dfeed`).
    pub magic: u32,
    /// Total DTB size in bytes.
    pub total_size: u32,
    /// Byte offset of the structure block.
    pub struct_offset: u32,
    /// Byte offset of the strings block.
    pub strings_offset: u32,
    /// Byte offset of the memory-reservation block.
    pub mem_rsvmap_offset: u32,
    /// DTB format version.
    pub version: u32,
    /// Lowest DTB version compatible with this blob.
    pub last_comp_version: u32,
    /// Physical ID of the boot CPU.
    pub boot_cpuid_phys: u32,
    /// Length of the strings block in bytes.
    pub strings_size: u32,
    /// Length of the structure block in bytes.
    pub struct_size: u32,
}

impl Header {
    /// Decodes the 40-byte big-endian DTB header at the start of `bytes`.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let header: &[u8; HEADER_SIZE] = bytes
            .get(..HEADER_SIZE)
            .ok_or(Error::InvalidFdt)?
            .try_into()
            .expect("header slice has exact length");
        let ([w0, w1, w2, w3, w4, w5, w6, w7, w8, w9], []) = header.as_chunks::<4>() else {
            unreachable!("40-byte header divides evenly into ten 4-byte words");
        };
        Ok(Self {
            magic: u32::from_be_bytes(*w0),
            total_size: u32::from_be_bytes(*w1),
            struct_offset: u32::from_be_bytes(*w2),
            strings_offset: u32::from_be_bytes(*w3),
            mem_rsvmap_offset: u32::from_be_bytes(*w4),
            version: u32::from_be_bytes(*w5),
            last_comp_version: u32::from_be_bytes(*w6),
            boot_cpuid_phys: u32::from_be_bytes(*w7),
            strings_size: u32::from_be_bytes(*w8),
            struct_size: u32::from_be_bytes(*w9),
        })
    }

    /// Writes this header in big-endian order into the first 40 bytes of `output`.
    pub(crate) fn write_to(&self, output: &mut [u8]) -> Result<()> {
        let dst = output.get_mut(..HEADER_SIZE).ok_or(Error::InvalidFdt)?;
        let words = [
            self.magic,
            self.total_size,
            self.struct_offset,
            self.strings_offset,
            self.mem_rsvmap_offset,
            self.version,
            self.last_comp_version,
            self.boot_cpuid_phys,
            self.strings_size,
            self.struct_size,
        ];
        for (slot, word) in dst.chunks_exact_mut(4).zip(words) {
            slot.copy_from_slice(&word.to_be_bytes());
        }
        Ok(())
    }
}

/// Validated section slices of a version-17 DTB blob.
pub struct Layout<'a> {
    /// Decoded and validated DTB header.
    pub header: Header,
    /// Raw memory-reservation block bytes up to and including the zero terminator.
    pub reservations: &'a [u8],
    /// Raw structure block bytes.
    pub structure: &'a [u8],
    pub(crate) strings: &'a [u8],
}

impl<'a> Layout<'a> {
    /// Parses and validates header alignment, section bounds, and ordering of a version-17 DTB.
    pub fn parse(source: &'a [u8]) -> Result<Self> {
        let header = Header::parse(source)?;
        if header.magic != MAGIC
            || header.version != SUPPORTED_VERSION
            || header.last_comp_version > header.version
        {
            return Err(Error::InvalidFdt);
        }

        let total_size = u32_to_usize(header.total_size)?;
        let rsv_start = u32_to_usize(header.mem_rsvmap_offset)?;
        let struct_start = u32_to_usize(header.struct_offset)?;
        let struct_len = u32_to_usize(header.struct_size)?;
        let strings_start = u32_to_usize(header.strings_offset)?;
        let strings_len = u32_to_usize(header.strings_size)?;

        if !(HEADER_SIZE..=source.len()).contains(&total_size)
            || !rsv_start.is_multiple_of(8)
            || !struct_start.is_multiple_of(4)
            || !strings_start.is_multiple_of(4)
        {
            return Err(Error::InvalidFdt);
        }

        let struct_end = struct_start
            .checked_add(struct_len)
            .ok_or(Error::Overflow)?;
        let strings_end = strings_start
            .checked_add(strings_len)
            .ok_or(Error::Overflow)?;
        if rsv_start < HEADER_SIZE
            || rsv_start > struct_start
            || struct_end > strings_start
            || strings_end > total_size
        {
            return Err(Error::InvalidFdt);
        }

        let reservations = reservation_block(&source[rsv_start..struct_start])?;
        Ok(Self {
            header,
            reservations,
            structure: &source[struct_start..struct_end],
            strings: &source[strings_start..strings_end],
        })
    }

    /// Returns a sequential token cursor over this layout's structure block.
    pub const fn tokens(&self) -> StructureCursor<'a> {
        StructureCursor::new(self.structure)
    }
}

/// Decoded token from a DTB structure block.
pub enum Token<'a> {
    /// Start of a node with its NUL-stripped UTF-8 name.
    BeginNode(&'a str),
    /// End of the innermost open node.
    EndNode,
    /// Node property with its string-table name offset and raw value bytes.
    Property {
        /// Byte offset of the NUL-terminated property name in the strings block.
        name_offset: usize,
        /// Unpadded property value bytes.
        value: &'a [u8],
    },
    /// Structure no-op word (`FDT_NOP`).
    Nop,
    /// End-of-structure marker (`FDT_END`).
    End,
}

/// Checked cursor walking tokens sequentially through a DTB structure block.
pub struct StructureCursor<'a> {
    total_len: usize,
    remaining: &'a [u8],
}

impl<'a> StructureCursor<'a> {
    /// Creates a cursor positioned at the start of a DTB structure block.
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self {
            total_len: bytes.len(),
            remaining: bytes,
        }
    }

    pub(crate) const fn offset(&self) -> usize {
        self.total_len - self.remaining.len()
    }

    pub(crate) const fn remaining(&self) -> &'a [u8] {
        self.remaining
    }

    /// Reads the next token and returns its starting byte offset alongside it.
    pub fn next_token(&mut self) -> Result<Option<(usize, Token<'a>)>> {
        if self.remaining.is_empty() {
            return Ok(None);
        }
        let start = self.offset();
        let token = match self.take_u32()? {
            BEGIN_NODE => Token::BeginNode(self.take_c_string()?),
            END_NODE => Token::EndNode,
            PROPERTY => {
                let length = u32_to_usize(self.take_u32()?)?;
                let name_offset = u32_to_usize(self.take_u32()?)?;
                let value = self.take_aligned(length)?;
                Token::Property { name_offset, value }
            }
            NOP => Token::Nop,
            END => Token::End,
            _ => return Err(Error::InvalidFdt),
        };
        Ok(Some((start, token)))
    }

    fn take_u32(&mut self) -> Result<u32> {
        let (word, rest) = self
            .remaining
            .split_first_chunk::<4>()
            .ok_or(Error::InvalidFdt)?;
        self.remaining = rest;
        Ok(u32::from_be_bytes(*word))
    }

    fn take_c_string(&mut self) -> Result<&'a str> {
        let cstr = CStr::from_bytes_until_nul(self.remaining).map_err(|_| Error::InvalidFdt)?;
        let name = cstr.to_str().map_err(|_| Error::InvalidFdt)?;
        let padded = cstr
            .to_bytes_with_nul()
            .len()
            .checked_next_multiple_of(4)
            .ok_or(Error::Overflow)?;
        let (_, rest) = self
            .remaining
            .split_at_checked(padded)
            .ok_or(Error::InvalidFdt)?;
        self.remaining = rest;
        Ok(name)
    }

    fn take_aligned(&mut self, length: usize) -> Result<&'a [u8]> {
        let padded = length.checked_next_multiple_of(4).ok_or(Error::Overflow)?;
        let (block, rest) = self
            .remaining
            .split_at_checked(padded)
            .ok_or(Error::InvalidFdt)?;
        self.remaining = rest;
        Ok(&block[..length])
    }
}

fn reservation_block(bytes: &[u8]) -> Result<&[u8]> {
    let entries = bytes
        .chunks_exact(RESERVATION_ENTRY_SIZE)
        .position(|entry| entry.iter().all(|&byte| byte == 0))
        .ok_or(Error::InvalidFdt)?
        + 1;
    Ok(&bytes[..entries * RESERVATION_ENTRY_SIZE])
}

pub(crate) fn string_at(strings: &[u8], offset: usize) -> Result<&str> {
    let tail = strings.get(offset..).ok_or(Error::InvalidFdt)?;
    CStr::from_bytes_until_nul(tail)
        .map_err(|_| Error::InvalidFdt)?
        .to_str()
        .map_err(|_| Error::InvalidFdt)
}

pub(crate) fn u32_to_usize(value: u32) -> Result<usize> {
    usize::try_from(value).map_err(|_| Error::Overflow)
}
