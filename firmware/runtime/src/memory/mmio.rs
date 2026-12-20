//! Bounded access to memory-mapped I/O (MMIO) device registers and coldboot range allocation.
//!
//! This module is the only place raw volatile MMIO pointers are permitted;
//! [`MmioRegion::read`] and [`MmioRegion::write`] are their sole users. Policy,
//! board, and driver crates forbid `unsafe` and must go through the handle.

use alloc::vec::Vec;
use core::mem::{align_of, size_of};

use super::{PhysAddr, PhysAddrRange, RegRange};
use crate::{Error, Result, sync::SpinLock};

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

/// Coldboot allocator handing out disjoint [`MmioRegion`] windows outside RAM,
/// firmware memory, and platform reservations.
pub(crate) struct MmioAllocator {
    free: Vec<PhysAddrRange>,
}

static MMIO_ALLOCATOR: SpinLock<Option<MmioAllocator>> = SpinLock::new(None);

impl MmioAllocator {
    /// Creates an allocator over physical ranges disjoint from RAM, firmware,
    /// and platform reservations.
    ///
    /// # Safety
    ///
    /// Every range in `ranges` must lie outside physical RAM, firmware memory,
    /// and reserved regions so volatile device accesses cannot alias Rust
    /// memory or corrupt Runtime state.
    unsafe fn new(ranges: Vec<PhysAddrRange>) -> Self {
        Self { free: ranges }
    }

    /// Opens the global coldboot MMIO allocator over validated non-RAM ranges.
    ///
    /// # Safety
    ///
    /// Every range in `ranges` must lie outside physical RAM, firmware memory,
    /// and reserved regions.
    pub(crate) unsafe fn open(ranges: Vec<PhysAddrRange>) {
        // SAFETY: Caller verified `ranges` exclude all RAM, firmware, and reservations.
        *MMIO_ALLOCATOR.lock() = Some(unsafe { Self::new(ranges) });
    }

    /// Closes the global coldboot MMIO allocator and frees its range list.
    pub(crate) fn close() {
        let _ = MMIO_ALLOCATOR.lock().take();
    }

    fn acquire(&mut self, target: PhysAddrRange) -> Result<MmioRegion> {
        let Some(index) = self
            .free
            .iter()
            .position(|candidate| candidate.contains(target))
        else {
            return Err(Error::Denied);
        };
        let containing = self.free.remove(index);
        let mut insert_at = index;
        if containing.start() < target.start() {
            self.free.insert(
                insert_at,
                PhysAddrRange::new(containing.start(), target.start())?,
            );
            insert_at += 1;
        }
        if target.end() < containing.end() {
            self.free.insert(
                insert_at,
                PhysAddrRange::new(target.end(), containing.end())?,
            );
        }
        // SAFETY: `MmioAllocator::new` guarantees `target` is outside RAM,
        // firmware, and reserved memory, and removal above grants it once.
        Ok(unsafe { MmioRegion::new(target) })
    }
}

/// A bounded MMIO register window outside physical RAM, firmware, and reservations.
///
/// Coldboot acquisition enforces non-overlapping allocation across drivers for
/// the lifetime of the firmware; handles may be cloned or sliced to share
/// access to the same register block once acquired. Ownership transfers from
/// platform initialization to a single driver, which becomes the sole owner of
/// the raw register block for the rest of boot; the handle is that driver's only
/// authority over those addresses and must not be reconstructed elsewhere.
///
/// Raw volatile MMIO pointer access is permitted only in this module, inside
/// [`Self::read`] and [`Self::write`]. Policy, board, and driver crates forbid
/// `unsafe` and work exclusively through this safe handle, so a new driver
/// cannot silently fall back to raw pointers.
///
/// Accesses are volatile and use native byte order. Hardware access faults are
/// not recovered.
#[derive(Clone, Debug)]
pub struct MmioRegion {
    range: PhysAddrRange,
}

impl MmioRegion {
    /// Creates an MMIO handle for a validated device register window.
    ///
    /// Crate-private: only Runtime's coldboot allocator constructs a region,
    /// then hands ownership to one driver for the rest of boot. Callers outside
    /// the crate must use [`Self::acquire`] and cannot rebuild a handle from a
    /// raw address.
    ///
    /// # Safety
    ///
    /// `range` must lie outside physical RAM, firmware memory, and reserved
    /// regions so aligned volatile reads and writes within `range` cannot
    /// alias or modify live Rust allocations, and hardware accesses to the
    /// mapped device registers must not trap.
    pub(crate) const unsafe fn new(range: PhysAddrRange) -> Self {
        Self { range }
    }

    /// Acquires a non-overlapping MMIO register window from a Runtime-validated
    /// [`RegRange`] during coldboot.
    ///
    /// Returns [`Error::InvalidState`] before coldboot opens the allocator or after
    /// coldboot finalization closes it, and [`Error::Denied`] if `range`
    /// overlaps RAM, ROM, reserved memory, boot buffers, or an already-acquired
    /// MMIO window.
    pub fn acquire(range: RegRange) -> Result<Self> {
        MMIO_ALLOCATOR
            .lock()
            .as_mut()
            .ok_or(Error::InvalidState)?
            .acquire(range.as_range())
    }

    /// Returns the physical-address range covered by this MMIO window.
    ///
    /// Crate-private: the authorized addresses stay inside Runtime so policy
    /// and driver crates cannot derive raw pointers from a region.
    #[inline]
    pub(crate) const fn range(&self) -> PhysAddrRange {
        self.range
    }

    /// Returns a subwindow starting `offset` bytes from the base of this region.
    pub fn slice(&self, offset: usize, len: usize) -> Result<Self> {
        let sub = self.range().subrange(offset, len)?;
        // SAFETY: `sub` is contained in `self.range`, which already satisfies `new`.
        Ok(unsafe { Self::new(sub) })
    }

    #[inline(always)]
    fn checked_address<T: MmioValue>(&self, offset: usize) -> Result<PhysAddr> {
        let access = self.range().subrange(offset, size_of::<T>())?;
        let address = access.start();
        if !address.is_aligned_to(align_of::<T>()) {
            return Err(Error::InvalidParam);
        }
        Ok(address)
    }

    /// Reads a value at byte offset `offset`.
    #[inline(always)]
    pub fn read<T: MmioValue>(&self, offset: usize) -> Result<T> {
        let address = self.checked_address::<T>(offset)?;
        // SAFETY: `MmioValue` is sealed to integers, `checked_address` verified
        // bounds and alignment, and `Self::new` guarantees the platform window
        // lies outside Rust allocations, does not modify Rust allocations, and
        // does not trap on aligned register accesses.
        Ok(unsafe { (address.as_usize() as *const T).read_volatile() })
    }

    /// Writes a value at byte offset `offset`.
    #[inline(always)]
    pub fn write<T: MmioValue>(&self, offset: usize, value: T) -> Result<()> {
        let address = self.checked_address::<T>(offset)?;
        // SAFETY: `MmioValue` is sealed to integers, `checked_address` verified
        // bounds and alignment, and `Self::new` guarantees the platform window
        // lies outside Rust allocations, does not modify Rust allocations, and
        // does not trap on aligned register accesses.
        unsafe { (address.as_usize() as *mut T).write_volatile(value) };
        Ok(())
    }
}
