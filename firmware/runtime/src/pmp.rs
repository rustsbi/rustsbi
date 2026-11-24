//! Physical memory protection (PMP) entries on the current hart.
//!
//! The [PMP specification](https://docs.riscv.org/reference/isa/v20260120/priv/machine.html#pmp)
//! defines the configuration-byte layout and synchronization requirements.

use csr::standard::isa::privileged::machine;
pub use machine::{PmpEntry, PmpPermission, PmpRange, read_pmpaddr as read_addr};

use crate::memory::PhysAddrRange;

/// A naturally aligned power-of-two (NAPOT) physical memory region (`size >= 8`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PmpNapotRegion {
    base: u64,
    size: u64,
    encoded_address: usize,
}

impl PmpNapotRegion {
    /// Creates a NAPOT region when `size >= 8`, `size` is a power of two,
    /// `base` is aligned to `size`, and the encoded `pmpaddr` fits the target XLEN.
    pub fn new(base: u64, size: u64) -> Option<Self> {
        if size < 8 || !size.is_power_of_two() || (base & (size - 1)) != 0 {
            return None;
        }
        let max_phys_end: u64 = if usize::BITS == 32 {
            1u64 << 34
        } else {
            1u64 << 56
        };
        let end = base.checked_add(size)?;
        if end > max_phys_end {
            return None;
        }
        let encoded = (base >> 2) | ((size >> 3) - 1);
        let encoded_address = usize::try_from(encoded).ok()?;
        Some(Self {
            base,
            size,
            encoded_address,
        })
    }

    /// Creates a NAPOT region `[base, base + size)` after verifying every
    /// non-empty `windows` range lies within it.
    pub fn coalesce_containing(base: u64, size: u64, windows: &[PhysAddrRange]) -> Option<Self> {
        if windows.is_empty() {
            return None;
        }
        let region = Self::new(base, size)?;
        let region_end = base.checked_add(size)?;
        for window in windows {
            let start = window.start().as_usize() as u64;
            let end = window.end().as_usize() as u64;
            if start < base || end > region_end {
                return None;
            }
        }
        Some(region)
    }

    /// Physical start address of the region.
    pub const fn base(self) -> u64 {
        self.base
    }

    /// Byte length of the region.
    pub const fn size(self) -> u64 {
        self.size
    }

    /// Encoded `pmpaddr` value for `PmpRange::Napot`.
    pub const fn encoded_address(self) -> usize {
        self.encoded_address
    }
}

const fn cfg_location(index: u8) -> (u8, usize) {
    let slot = index % size_of::<usize>() as u8;
    // The first entry of pmpcfgN is 4*N. An RV64 word spans eight entries.
    let cfg_reg = (index - slot) / 4;
    (cfg_reg, slot as usize)
}

/// Writes the encoded address, then the configuration byte for PMP entry `index`.
///
/// Returns `false` for indices outside 0 through 63 without accessing a CSR.
/// A successful instruction can still leave a locked entry unchanged or read
/// back a WARL value different from the request. Use [`read_entry`] to check it.
///
/// # Safety
///
/// 1. Execute in M-mode on a hart implementing the selected CSRs and exclude
///    other writers to the address and its containing configuration word.
/// 2. Keep firmware and lower-mode accesses valid through both writes. A
///    following TOR entry uses this address as its lower bound as well.
/// 3. Synchronize translations before relying on the new permissions.
pub unsafe fn write_entry(index: u8, entry: PmpEntry, addr: usize) -> bool {
    let (cfg_reg, slot) = cfg_location(index);
    let Some(current) = machine::read_pmpcfg(cfg_reg) else {
        return false;
    };
    // SAFETY:
    // 1. The caller owns these CSRs and permits the old configuration to match
    //    the new address between the two writes.
    // 2. The mask preserves every neighbouring entry in the same word.
    unsafe {
        if !machine::write_pmpaddr(index, addr) {
            return false;
        }
        let shift = slot * 8;
        let updated = (current & !(0xffusize << shift)) | ((entry.bits() as usize) << shift);
        machine::write_pmpcfg(cfg_reg, updated)
    }
}

/// Reads the configuration byte and encoded address of a PMP entry.
///
/// The pair is not an atomic snapshot. Indices outside 0 through 63 yield
/// `None`. Missing CSRs at a valid index raise an illegal-instruction exception.
pub fn read_entry(index: u8) -> Option<(PmpEntry, usize)> {
    let (cfg_reg, slot) = cfg_location(index);
    let word = machine::read_pmpcfg(cfg_reg)?;
    let addr = machine::read_pmpaddr(index)?;
    let entry = PmpEntry::from_bits_truncate((word >> (slot * 8)) as u8);
    Some((entry, addr))
}
