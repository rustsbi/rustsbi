//! Linker-defined firmware image boundaries.

use super::{PhysAddr, PhysAddrRange};
use crate::{Error, Result};

/// Linker-defined boundaries of the linked firmware image (excluding dynamic secondary stacks).
#[derive(Clone, Copy)]
pub(crate) struct LinkedImage {
    range: PhysAddrRange,
    rodata_start: PhysAddr,
}

impl LinkedImage {
    /// Reads the relocated addresses of Runtime's linker-defined image symbols.
    pub(crate) fn current() -> Result<Self> {
        let (start, rodata_start, heap_start, heap_end, end): (usize, usize, usize, usize, usize);
        // SAFETY: `lla` computes linker-symbol addresses without dereferencing them.
        unsafe {
            core::arch::asm!(
                "lla {start}, sbi_start",
                "lla {rodata_start}, sbi_rodata_start",
                "lla {heap_start}, sbi_heap_start",
                "lla {heap_end}, sbi_heap_end",
                "lla {end}, sbi_end",
                start = out(reg) start,
                rodata_start = out(reg) rodata_start,
                heap_start = out(reg) heap_start,
                heap_end = out(reg) heap_end,
                end = out(reg) end,
                options(nomem, nostack),
            );
        }
        let range = PhysAddrRange::new(PhysAddr::new(start), PhysAddr::new(end))?;
        let rodata_start = PhysAddr::new(rodata_start);
        let heap = PhysAddrRange::new(PhysAddr::new(heap_start), PhysAddr::new(heap_end))?;
        if !range.contains(heap) || !range.contains_address(rodata_start) {
            return Err(Error::InvalidParam);
        }
        Ok(Self {
            range,
            rodata_start,
        })
    }

    /// Returns the complete linked image span (`sbi_start..sbi_end`).
    #[inline]
    pub(crate) const fn range(self) -> PhysAddrRange {
        self.range
    }

    /// Returns the `.rodata` boundary (`sbi_rodata_start`) separating code and data in PMP.
    #[inline]
    pub(crate) const fn rodata_start(self) -> PhysAddr {
        self.rodata_start
    }
}
