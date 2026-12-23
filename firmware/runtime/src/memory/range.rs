//! Non-empty physical-address ranges.

use alloc::vec::Vec;
use core::mem::{align_of, size_of};

use super::PhysAddr;
use crate::{Error, Result};

/// A non-empty half-open range of physical addresses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhysAddrRange {
    start: PhysAddr,
    end: PhysAddr,
}

impl PhysAddrRange {
    /// Creates the half-open range `[start, end)`.
    ///
    /// Returns [`Error::InvalidParam`] when the range is empty or reversed.
    pub fn new(start: PhysAddr, end: PhysAddr) -> Result<Self> {
        if start >= end {
            return Err(Error::InvalidParam);
        }
        Ok(Self { start, end })
    }

    /// Creates the half-open range `[start, start + len)`.
    ///
    /// Returns [`Error::InvalidParam`] when `len` is zero and [`Error::InvalidAddress`]
    /// when the end address is not representable.
    pub fn from_start_len(start: PhysAddr, len: usize) -> Result<Self> {
        Self::new(start, start.checked_add(len).ok_or(Error::InvalidAddress)?)
    }

    /// Returns the first address in the range.
    #[inline]
    pub const fn start(self) -> PhysAddr {
        self.start
    }

    /// Returns the first address after the range.
    #[inline]
    pub const fn end(self) -> PhysAddr {
        self.end
    }

    /// Returns the size of the range in bytes.
    #[inline]
    pub const fn size(self) -> usize {
        self.end.as_usize() - self.start.as_usize()
    }

    /// Returns whether both bounds are aligned to `alignment`.
    #[inline]
    pub const fn has_aligned_bounds(self, alignment: usize) -> bool {
        self.start.is_aligned_to(alignment) && self.end.is_aligned_to(alignment)
    }

    /// Returns whether `other` lies entirely within this range.
    pub fn contains(self, other: Self) -> bool {
        self.start <= other.start && other.end <= self.end
    }

    /// Returns whether `address` lies within `[start, end)`.
    pub const fn contains_address(self, address: PhysAddr) -> bool {
        self.start.as_usize() <= address.as_usize() && address.as_usize() < self.end.as_usize()
    }

    pub(crate) fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }

    /// Returns the parts of this range outside all `excluded` ranges.
    pub(super) fn excluding(self, excluded: &[Self]) -> Vec<Self> {
        let mut subtracted: Vec<_> = excluded
            .iter()
            .filter_map(|range| {
                let start = self.start.max(range.start);
                let end = self.end.min(range.end);
                (start < end).then_some(Self { start, end })
            })
            .collect();
        subtracted.sort_unstable_by_key(|range| range.start());

        let mut result = Vec::new();
        let mut cursor = self.start;
        for range in subtracted {
            if cursor < range.start {
                result.push(Self {
                    start: cursor,
                    end: range.start,
                });
            }
            cursor = cursor.max(range.end);
        }
        if cursor < self.end {
            result.push(Self {
                start: cursor,
                end: self.end,
            });
        }
        result
    }

    /// Checks that a naturally aligned access of type `T` fits in this range.
    #[inline(always)]
    pub(super) fn checked_address<T>(self, offset: usize) -> Result<PhysAddr> {
        let address = self.subrange(offset, size_of::<T>())?.start();
        if !address.is_aligned_to(align_of::<T>()) {
            return Err(Error::InvalidParam);
        }
        Ok(address)
    }

    /// Returns the non-empty subrange beginning `offset` bytes from `start`.
    ///
    /// Returns [`Error::InvalidParam`] when the requested bytes extend beyond
    /// this range or `len` is zero, and [`Error::InvalidAddress`] when either
    /// address calculation cannot be represented.
    pub fn subrange(self, offset: usize, len: usize) -> Result<Self> {
        if len == 0 {
            return Err(Error::InvalidParam);
        }
        let start = self
            .start
            .checked_add(offset)
            .ok_or(Error::InvalidAddress)?;
        let end = start.checked_add(len).ok_or(Error::InvalidAddress)?;
        if end > self.end {
            return Err(Error::InvalidParam);
        }
        Ok(Self { start, end })
    }
}

/// A validated device-register window minted by Runtime from the boot FDT or a
/// recognized SoC descriptor.
///
/// External crates cannot construct a `RegRange` from arbitrary physical
/// addresses; they may only inspect its bounds or narrow it with
/// [`Self::subrange`] before calling [`super::MmioRegion::acquire`] or
/// [`super::ShmemRegion::acquire`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RegRange(PhysAddrRange);

impl RegRange {
    pub(crate) const fn new(range: PhysAddrRange) -> Self {
        Self(range)
    }

    pub(crate) fn from_start_len(start: PhysAddr, len: usize) -> Result<Self> {
        PhysAddrRange::from_start_len(start, len).map(Self)
    }

    /// Returns the underlying physical-address range.
    #[inline]
    pub const fn as_range(self) -> PhysAddrRange {
        self.0
    }

    /// Returns the first address in the register window.
    #[inline]
    pub const fn start(self) -> PhysAddr {
        self.0.start()
    }

    /// Returns the first address after the register window.
    #[inline]
    pub const fn end(self) -> PhysAddr {
        self.0.end()
    }

    /// Returns the size of the register window in bytes.
    #[inline]
    pub const fn size(self) -> usize {
        self.0.size()
    }

    /// Returns whether both bounds are aligned to `alignment`.
    #[inline]
    pub const fn has_aligned_bounds(self, alignment: usize) -> bool {
        self.0.has_aligned_bounds(alignment)
    }

    /// Returns whether `other` lies entirely within this register window.
    pub fn contains(self, other: PhysAddrRange) -> bool {
        self.0.contains(other)
    }

    /// Returns a narrower validated register window starting `offset` bytes from `start`.
    pub fn subrange(self, offset: usize, len: usize) -> Result<Self> {
        self.0.subrange(offset, len).map(Self)
    }
}
