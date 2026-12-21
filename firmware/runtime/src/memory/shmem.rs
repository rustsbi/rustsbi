//! Bounded word access to platform-owned shared memory.

use core::mem::size_of;

use super::{DeviceMemoryAllocator, PhysAddrRange, RegRange};
use crate::{Error, Result};

/// A bounded capability for shared memory reported by the trusted platform.
///
/// Access is limited to aligned 32-bit words. The platform must keep the region
/// valid and accessible for the lifetime of this handle.
#[derive(Clone, Copy, Debug)]
pub struct ShmemRegion {
    range: PhysAddrRange,
}

impl ShmemRegion {
    /// Acquires bounded access to shared memory reported by the trusted platform.
    ///
    /// Runtime requires aligned 32-bit words in an unclaimed device window
    /// or eligible `no-map` reservation outside firmware, ROM and boot buffers.
    /// The platform must assign the region and ensure accessibility and peer
    /// coherence. A `no-map` reservation does not itself deny S/U-mode access.
    pub fn acquire(range: RegRange) -> Result<Self> {
        let range = range.as_range();
        if !range.has_aligned_bounds(size_of::<u32>()) {
            return Err(Error::InvalidParam);
        }
        DeviceMemoryAllocator::allocate_shmem(range)?;
        Ok(Self { range })
    }

    /// Returns the physical range covered by this capability.
    #[inline]
    pub const fn range(self) -> PhysAddrRange {
        self.range
    }

    /// Reads one native-endian word at byte offset `offset`.
    pub fn read_u32(self, offset: usize) -> Result<u32> {
        let address = self.range.checked_address::<u32>(offset)?;
        let value;
        // SAFETY: `ShmemRegion::acquire` claimed an aligned, exclusive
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
        let address = self.range.checked_address::<u32>(offset)?;
        // SAFETY: `ShmemRegion::acquire` claimed an aligned, exclusive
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
