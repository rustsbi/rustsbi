//! SBI shared-memory address validation helpers.

use runtime::{
    Error, Result,
    memory::{PhysAddr, PhysAddrRange, SupervisorRam},
    rustsbi::{SbiRet, SharedPtr},
};

pub(super) fn is_disable_sentinel<T>(ptr: SharedPtr<T>) -> bool {
    ptr.phys_addr_lo() == usize::MAX && ptr.phys_addr_hi() == usize::MAX
}

/// Validates that a `(phys_addr_lo, phys_addr_hi, len)` range fits in native
/// physical address space and lies within registered supervisor RAM.
pub(super) fn validate_ram(lo: usize, hi: usize, len: usize) -> Result<SupervisorRam> {
    if hi != 0 {
        return Err(Error::InvalidAddress);
    }
    let range =
        PhysAddrRange::from_start_len(PhysAddr::new(lo), len).map_err(|_| Error::InvalidAddress)?;
    SupervisorRam::validate(range).map_err(|_| Error::InvalidAddress)
}

/// Validates an SBI shared-memory request's alignment, address width, and RAM bounds.
pub(super) fn validate_region<T>(
    ptr: SharedPtr<T>,
    alignment: usize,
    len: usize,
) -> Result<SupervisorRam, SbiRet> {
    let start = PhysAddr::new(ptr.phys_addr_lo());
    // Report misalignment before checking whether the address fits in a native word.
    if !start.is_aligned_to(alignment) {
        return Err(SbiRet::invalid_param());
    }
    validate_ram(ptr.phys_addr_lo(), ptr.phys_addr_hi(), len).map_err(|_| SbiRet::invalid_address())
}
