//! Bounded word access to platform-owned shared memory.

use core::mem::{align_of, size_of};

use super::{PhysAddr, PhysAddrRange, ResourceMap};
use crate::{Error, Result};

/// A bounded capability for shared memory reported by the trusted platform.
///
/// Access is limited to aligned 32-bit words. The platform must keep the region
/// valid and accessible for the lifetime of this handle.
#[derive(Clone, Copy, Debug)]
pub struct Shmem {
    range: PhysAddrRange,
}

impl Shmem {
    /// Creates a capability for a validated shared-memory range.
    ///
    /// # Safety
    ///
    /// `range` must refer to accessible shared memory and must not overlap live
    /// firmware allocations or next-stage handoff memory.
    pub(super) const unsafe fn new(range: PhysAddrRange) -> Self {
        Self { range }
    }

    /// Acquires bounded access to shared memory reported by the trusted platform.
    ///
    /// Runtime verifies 4-byte alignment and carves `range` exclusively from
    /// non-RAM space or enabled `/reserved-memory` `no-map` regions outside
    /// firmware, mapped ROM, and boot buffers. Accessibility, peer coherence,
    /// and any S/U-mode PMP denial rely on the caller and trusted platform.
    pub fn acquire(range: PhysAddrRange) -> Result<Self> {
        ResourceMap::acquire_shmem(range)
    }

    /// Returns the physical range covered by this capability.
    #[inline]
    pub const fn range(self) -> PhysAddrRange {
        self.range
    }

    fn checked_address(self, offset: usize) -> Result<PhysAddr> {
        let access = self.range.subrange(offset, size_of::<u32>())?;
        let address = access.start();
        if !address.is_aligned_to(align_of::<u32>()) {
            return Err(Error::InvalidParam);
        }
        Ok(address)
    }

    /// Reads one native-endian word at byte offset `offset`.
    pub fn read_u32(self, offset: usize) -> Result<u32> {
        let address = self.checked_address(offset)?;
        let value;
        // SAFETY: `ResourceMap::acquire_shmem` carved an aligned, exclusive
        // range outside ordinary RAM, firmware, and boot buffers. The trusted
        // platform guarantees accessible shared memory. `checked_address` bounds
        // the aligned word access without creating a Rust reference.
        unsafe {
            core::arch::asm!(
                "lw {value}, 0({address})",
                value = out(reg) value,
                address = in(reg) address.as_usize(),
                options(nostack, preserves_flags),
            );
        }
        Ok(value)
    }

    /// Writes one native-endian word at byte offset `offset`.
    pub fn write_u32(self, offset: usize, value: u32) -> Result<()> {
        let address = self.checked_address(offset)?;
        // SAFETY: `ResourceMap::acquire_shmem` carved an aligned, exclusive
        // range outside ordinary RAM, firmware, and boot buffers. The trusted
        // platform guarantees accessible shared memory. `checked_address` bounds
        // the aligned word access without creating a Rust reference.
        unsafe {
            core::arch::asm!(
                "sw {value}, 0({address})",
                value = in(reg) value,
                address = in(reg) address.as_usize(),
                options(nostack, preserves_flags),
            );
        }
        Ok(())
    }
}
