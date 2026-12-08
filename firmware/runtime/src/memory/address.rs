//! Physical address values.

use crate::Error;

/// An address in the physical address space.
///
/// The current representation supports platforms whose physical-address
/// width does not exceed the native pointer width (`usize`, which equals XLEN
/// on RISC-V). Wider physical addresses, such as a 34-bit physical address on
/// RV32, require a different representation and are not supported.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PhysAddr(usize);

impl PhysAddr {
    /// Creates a physical-address value.
    #[inline]
    pub const fn new(value: usize) -> Self {
        Self(value)
    }

    /// Returns the address as a native integer.
    #[inline]
    pub const fn as_usize(self) -> usize {
        self.0
    }

    /// Returns the address as a 64-bit integer.
    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0 as u64
    }

    /// Adds a byte offset without wrapping.
    #[inline]
    pub const fn checked_add(self, offset: usize) -> Option<Self> {
        match self.0.checked_add(offset) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    /// Rounds down to a multiple of `alignment`, or returns `None` for zero.
    #[inline]
    pub const fn checked_align_down(self, alignment: usize) -> Option<Self> {
        match self.0.checked_rem(alignment) {
            Some(offset) => Some(Self(self.0 - offset)),
            None => None,
        }
    }

    /// Returns whether the address is a multiple of `alignment`.
    ///
    /// A zero alignment is invalid and returns `false`.
    #[inline]
    pub const fn is_aligned_to(self, alignment: usize) -> bool {
        alignment != 0 && self.0.is_multiple_of(alignment)
    }
}

impl TryFrom<u64> for PhysAddr {
    type Error = Error;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        usize::try_from(value)
            .map(Self)
            .map_err(|_| Error::InvalidAddress)
    }
}
