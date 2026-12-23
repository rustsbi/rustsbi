//! Coldboot ownership of MMIO and shared-memory ranges.

use alloc::vec::Vec;

use super::PhysAddrRange;
use crate::{Error, Result, sync::SpinLock};

/// Coldboot device allocator. Each list is sorted and internally disjoint.
/// Only `allocated` changes as drivers acquire MMIO or shared memory.
pub(crate) struct DeviceMemoryAllocator {
    device_ranges: Vec<PhysAddrRange>,
    reserved_shmem: Vec<PhysAddrRange>,
    allocated: Vec<PhysAddrRange>,
}

static ALLOCATOR: SpinLock<Option<DeviceMemoryAllocator>> = SpinLock::new(None);

impl DeviceMemoryAllocator {
    pub(super) fn new(
        device_ranges: Vec<PhysAddrRange>,
        reserved_shmem: Vec<PhysAddrRange>,
    ) -> Self {
        Self {
            device_ranges,
            reserved_shmem,
            allocated: Vec::new(),
        }
    }

    /// Opens device acquisition for the duration of the coldboot callback.
    ///
    /// # Safety
    ///
    /// Open exactly once, using the final firmware extent and all boot buffers
    /// when deriving the candidate ranges from the platform's physical memory map.
    pub(crate) unsafe fn open(self) {
        *ALLOCATOR.lock() = Some(self);
    }

    /// Closes coldboot acquisition and frees the range lists.
    pub(crate) fn close() {
        let _ = ALLOCATOR.lock().take();
    }

    /// Claims one non-overlapping MMIO window from the available MMIO space.
    pub(super) fn allocate_mmio(range: PhysAddrRange) -> Result<()> {
        let mut guard = ALLOCATOR.lock();
        let alloc = guard.as_mut().ok_or(Error::InvalidState)?;
        if !contains(&alloc.device_ranges, range) {
            return Err(Error::Denied);
        }
        alloc.allocate(range)
    }

    /// Claims one non-overlapping shared-memory range outside RAM or in `no-map` reserved memory.
    pub(super) fn allocate_shmem(range: PhysAddrRange) -> Result<()> {
        let mut guard = ALLOCATOR.lock();
        let alloc = guard.as_mut().ok_or(Error::InvalidState)?;
        if !contains(&alloc.device_ranges, range) && !contains(&alloc.reserved_shmem, range) {
            return Err(Error::Denied);
        }
        alloc.allocate(range)
    }

    fn allocate(&mut self, range: PhysAddrRange) -> Result<()> {
        // If the first claim ending after our start is clear, so are all later ones.
        let index = self.allocated.partition_point(|r| r.end() <= range.start());
        if self.allocated.get(index).is_some_and(|r| r.overlaps(range)) {
            return Err(Error::Denied);
        }
        self.allocated.insert(index, range);
        Ok(())
    }
}

fn contains(ranges: &[PhysAddrRange], target: PhysAddrRange) -> bool {
    let index = ranges.partition_point(|r| r.end() <= target.start());
    ranges.get(index).is_some_and(|r| r.contains(target))
}
