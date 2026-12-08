//! OpenSBI `fw_dynamic` boot handoff parsing.
//!
//! Reference: <https://github.com/riscv-software-src/opensbi/blob/019a8e69a1dc0c0f011fabd0372e1ba80e40dd7c/include/sbi/fw_dynamic.h>.

use riscv_csr_spec::standard::isa::values::status::Privilege;

use super::NextStageTarget;
use crate::{
    Error, Result,
    memory::{PhysAddr, PhysAddrRange},
};

/// Decoded snapshot of the loader's `fw_dynamic` record.
#[derive(Clone, Copy)]
pub(super) struct DynamicInfo {
    record_range: PhysAddrRange,
    boot_hart: Option<usize>,
    next_addr: PhysAddr,
    next_mode: usize,
}

impl DynamicInfo {
    /// Reads the header and version-specific words using volatile word loads.
    ///
    /// # Safety
    ///
    /// For a nonzero, word-aligned address, the loader must supply a readable,
    /// initialized `fw_dynamic` record in ordinary RAM outside Rust allocations.
    pub(super) unsafe fn read(address: PhysAddr) -> Result<Self> {
        let word_size = size_of::<usize>();
        let base = address.as_usize();
        if base == 0 || !base.is_multiple_of(word_size) {
            return Err(Error::InvalidParam);
        }
        address
            .checked_add(2 * word_size)
            .ok_or(Error::InvalidParam)?;
        // SAFETY: Caller guarantees two readable, initialized header words.
        let magic = unsafe { read_word(base, 0) };
        let version = unsafe { read_word(base, 1) };
        if magic != 0x4942_534f {
            return Err(Error::InvalidParam);
        }
        let word_count = match version {
            1 => 5,
            2 => 6,
            _ => return Err(Error::InvalidParam),
        };
        let record_range = PhysAddrRange::from_start_len(address, word_count * word_size)
            .map_err(|_| Error::InvalidParam)?;
        let next_addr = unsafe { read_word(base, 2) };
        let next_mode = unsafe { read_word(base, 3) };
        let boot_hart = if version == 2 {
            let hart = unsafe { read_word(base, 5) };
            (hart != usize::MAX).then_some(hart)
        } else {
            None
        };
        Ok(Self {
            record_range,
            boot_hart,
            next_addr: PhysAddr::new(next_addr),
            next_mode,
        })
    }

    #[inline]
    pub(super) const fn record_range(self) -> PhysAddrRange {
        self.record_range
    }

    #[inline]
    pub(super) const fn boot_hart(self) -> Option<usize> {
        self.boot_hart
    }

    pub(super) fn next_stage(self) -> Result<NextStageTarget> {
        let mode = Privilege::try_from(self.next_mode).map_err(|_| Error::InvalidParam)?;
        Ok(NextStageTarget {
            mode,
            entry: self.next_addr,
        })
    }
}

unsafe fn read_word(base: usize, word_index: usize) -> usize {
    let address = base + word_index * size_of::<usize>();
    unsafe { (address as *const usize).read_volatile() }
}
