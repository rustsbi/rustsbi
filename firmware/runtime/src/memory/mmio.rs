//! Bounded access to memory-mapped I/O (MMIO) device registers.

use super::{DeviceMemoryAllocator, PhysAddrRange, RegRange};
use crate::Result;

mod sealed {
    pub trait Sealed {}
}

/// A fixed-width integer supported by [`MmioRegion`].
///
/// This trait is sealed and implemented for `u8`, `u16`, and `u32`, as well as
/// `u64` on 64-bit targets.
pub trait MmioValue: sealed::Sealed + Copy {}

macro_rules! impl_mmio_value {
    ($($value:ty),* $(,)?) => {
        $(
            impl sealed::Sealed for $value {}
            impl MmioValue for $value {}
        )*
    };
}

impl_mmio_value!(u8, u16, u32);

// A volatile `u64` may compile into multiple device accesses on a 32-bit
// target, so it is not offered as one fixed-width MMIO operation there.
#[cfg(target_pointer_width = "64")]
impl_mmio_value!(u64);

/// A bounded MMIO register window outside physical RAM, firmware, and reservations.
///
/// Coldboot acquisition enforces non-overlapping claims across drivers for
/// the lifetime of the firmware; handles may be cloned or sliced to share
/// access to the same register block once acquired. Raw volatile MMIO accesses
/// are confined to this type while policy and driver crates forbid `unsafe`.
/// Accesses are volatile and use native byte order. Hardware access faults are
/// not recovered.
#[derive(Clone, Debug)]
pub struct MmioRegion {
    range: PhysAddrRange,
}

impl MmioRegion {
    /// Creates an MMIO handle for a validated device register window.
    ///
    /// # Safety
    ///
    /// `range` must lie outside physical RAM, firmware memory, and reserved
    /// regions so aligned volatile reads and writes within `range` cannot
    /// alias or modify live Rust allocations, and hardware accesses to the
    /// mapped device registers must not trap.
    const unsafe fn new(range: PhysAddrRange) -> Self {
        Self { range }
    }

    /// Acquires a non-overlapping MMIO register window from a Runtime-validated
    /// [`RegRange`] during coldboot.
    ///
    /// Returns [`crate::Error::InvalidState`] outside the coldboot callback and
    /// [`crate::Error::Denied`] if `range` overlaps system RAM, ROM, reserved memory,
    /// boot buffers, or a prior MMIO or shared-memory claim.
    pub fn acquire(range: RegRange) -> Result<Self> {
        let range = range.as_range();
        DeviceMemoryAllocator::allocate_mmio(range)?;
        // SAFETY: The allocator excludes RAM, reservations, ROM and boot buffers
        // and grants this window once. The boot FDT or SoC descriptor supplying
        // the RegRange identifies accessible device registers.
        Ok(unsafe { Self::new(range) })
    }

    /// Returns the physical-address range covered by this MMIO window.
    #[inline]
    pub const fn range(&self) -> PhysAddrRange {
        self.range
    }

    /// Returns a subwindow starting `offset` bytes from the base of this region.
    pub fn slice(&self, offset: usize, len: usize) -> Result<Self> {
        let sub = self.range.subrange(offset, len)?;
        // SAFETY: `sub` is contained in `self.range`, which already satisfies `new`.
        Ok(unsafe { Self::new(sub) })
    }

    /// Reads a value at byte offset `offset`.
    #[inline(always)]
    pub fn read<T: MmioValue>(&self, offset: usize) -> Result<T> {
        let address = self.range.checked_address::<T>(offset)?;
        // SAFETY: `MmioValue` is sealed to integers, `checked_address` verified
        // bounds and alignment, and `Self::new` guarantees the platform window
        // lies outside Rust allocations, does not modify Rust allocations, and
        // does not trap on aligned register accesses.
        Ok(unsafe { (address.as_usize() as *const T).read_volatile() })
    }

    /// Writes a value at byte offset `offset`.
    #[inline(always)]
    pub fn write<T: MmioValue>(&self, offset: usize, value: T) -> Result<()> {
        let address = self.range.checked_address::<T>(offset)?;
        // SAFETY: `MmioValue` is sealed to integers, `checked_address` verified
        // bounds and alignment, and `Self::new` guarantees the platform window
        // lies outside Rust allocations, does not modify Rust allocations, and
        // does not trap on aligned register accesses.
        unsafe { (address.as_usize() as *mut T).write_volatile(value) };
        Ok(())
    }
}
