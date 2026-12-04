//! Raw access to the device tree handed off by the previous stage.
//!
//! The non-volatile source read here applies only to the early phase before
//! `prepare_traps()` installs trap state. It does not cover `SupervisorMemory`,
//! arbitrary physical memory, or any access after supervisor or
//! virtual-supervisor execution begins.

use fdt::Fdt;

use crate::memory::PhysAddr;
use crate::{Error, Result};

/// Returns the complete FDT byte range described by an entry-point address.
///
/// # Safety
///
/// Call only before `prepare_traps()` installs trap state. The
/// caller must ensure that `address` is non-null and that the fixed FDT
/// header plus the complete span declared by its `totalsize` field are
/// readable and unchanged for the returned slice's lifetime.
pub(super) unsafe fn fdt_source<'a>(address: PhysAddr) -> Result<&'a [u8]> {
    if address.as_usize() == 0 {
        return Err(Error::InvalidArgs);
    }
    // SAFETY: the caller guarantees that the address points to a readable FDT
    // header and complete declared span.
    let fdt = unsafe { Fdt::from_ptr(address.as_usize() as *const u8) }
        .map_err(|_| Error::InvalidArgs)?;
    // SAFETY: the same caller guarantee covers the complete `totalsize` span.
    Ok(unsafe { core::slice::from_raw_parts(address.as_usize() as *const u8, fdt.total_size()) })
}

/// Writes `source` to the next-stage DTB destination and zeroes the padding.
///
/// The write is volatile because the destination lies outside every Rust
/// allocation. Byte order and `totalsize` handling belong to the caller.
///
/// # Safety
///
/// - `destination` must reference exclusive, writable ordinary RAM of at
///   least `capacity` bytes, live for the write.
/// - The destination span must not overlap any Rust allocation.
/// - `source.len() <= capacity` and the whole `destination + capacity` span
///   must be free of address overflow.
pub(super) unsafe fn write_dtb(destination: PhysAddr, source: &[u8], capacity: usize) {
    let base = destination.as_usize();
    for (offset, byte) in source.iter().enumerate() {
        // SAFETY: the caller guarantees the exclusive destination span covers
        // every `base + offset` below `capacity`.
        unsafe { ((base + offset) as *mut u8).write_volatile(*byte) };
    }
    for offset in source.len()..capacity {
        // SAFETY: the same exclusive destination span covers the padding.
        unsafe { ((base + offset) as *mut u8).write_volatile(0) };
    }
}
