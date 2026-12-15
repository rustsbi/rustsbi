//! Coldboot ownership of MMIO and shared-memory ranges.

use alloc::vec::Vec;
use core::mem::size_of;

use super::{MmioRegion, PhysAddr, PhysAddrRange, Shmem};
use crate::{Error, Result, sync::SpinLock};

/// Coldboot allocator over disjoint non-RAM MMIO space and `no-map` reserved memory.
pub(crate) struct ResourceMap {
    free_mmio: Vec<PhysAddrRange>,
    free_reserved: Vec<PhysAddrRange>,
}

static RESOURCE_MAP: SpinLock<Option<ResourceMap>> = SpinLock::new(None);

impl ResourceMap {
    /// Opens coldboot acquisition over validated MMIO space and `no-map` reserved ranges.
    ///
    /// # Safety
    ///
    /// `free_mmio` must lie outside RAM, firmware, reservations, mapped ROM, and boot
    /// buffers. `no_map_reserved` must come from enabled `/reserved-memory` `no-map`
    /// nodes, and `reserved_excluded` must cover firmware, mapped ROM, FDT source and
    /// destination buffers, and any dynamic handoff record.
    pub(crate) unsafe fn open(
        free_mmio: Vec<PhysAddrRange>,
        no_map_reserved: Vec<PhysAddrRange>,
        reserved_excluded: &[PhysAddrRange],
    ) {
        let mut excluded = Vec::with_capacity(reserved_excluded.len() + 1);
        excluded.extend_from_slice(reserved_excluded);
        excluded.push(
            PhysAddrRange::new(PhysAddr::new(0), PhysAddr::new(1)).expect("non-empty null range"),
        );
        let free_reserved = merge_ranges(no_map_reserved)
            .into_iter()
            .flat_map(|range| range.excluding(&excluded))
            .collect();
        *RESOURCE_MAP.lock() = Some(Self {
            free_mmio,
            free_reserved,
        });
    }

    /// Closes coldboot acquisition and frees the remaining range lists.
    pub(crate) fn close() {
        let _ = RESOURCE_MAP.lock().take();
    }

    /// Claims one non-overlapping MMIO window from the available MMIO space.
    pub(crate) fn acquire_mmio(range: PhysAddrRange) -> Result<MmioRegion> {
        let mut guard = RESOURCE_MAP.lock();
        let map = guard.as_mut().ok_or(Error::InvalidState)?;
        if !carve(&mut map.free_mmio, range)? {
            return Err(Error::Denied);
        }
        // SAFETY: `free_mmio` excludes RAM, firmware, reservations, mapped ROM,
        // and boot buffers, and carving above grants `range` exclusively.
        Ok(unsafe { MmioRegion::new(range) })
    }

    /// Claims one non-overlapping shared-memory range outside RAM or in `no-map` reserved memory.
    pub(crate) fn acquire_shmem(range: PhysAddrRange) -> Result<Shmem> {
        if !range.has_aligned_bounds(size_of::<u32>()) {
            return Err(Error::InvalidParam);
        }
        let mut guard = RESOURCE_MAP.lock();
        let map = guard.as_mut().ok_or(Error::InvalidState)?;
        if !carve(&mut map.free_mmio, range)? && !carve(&mut map.free_reserved, range)? {
            return Err(Error::Denied);
        }
        // SAFETY: `range` is 4-byte aligned, carved exclusively from non-RAM space
        // or `no-map` reserved memory outside firmware, ROM, and boot buffers.
        // Accessibility and peer coherence rely on the trusted platform report.
        Ok(unsafe { Shmem::new(range) })
    }
}

fn carve(pool: &mut Vec<PhysAddrRange>, target: PhysAddrRange) -> Result<bool> {
    let Some(index) = pool.iter().position(|candidate| candidate.contains(target)) else {
        return Ok(false);
    };
    let containing = pool.remove(index);
    let mut insert_at = index;
    if containing.start() < target.start() {
        pool.insert(
            insert_at,
            PhysAddrRange::new(containing.start(), target.start())?,
        );
        insert_at += 1;
    }
    if target.end() < containing.end() {
        pool.insert(
            insert_at,
            PhysAddrRange::new(target.end(), containing.end())?,
        );
    }
    Ok(true)
}

fn merge_ranges(mut ranges: Vec<PhysAddrRange>) -> Vec<PhysAddrRange> {
    ranges.sort_unstable_by_key(|range| range.start());
    let mut merged: Vec<PhysAddrRange> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(previous) if range.start() <= previous.end() => {
                let end = previous.end().max(range.end());
                *previous = PhysAddrRange::new(previous.start(), end)
                    .expect("merged range remains non-empty");
            }
            _ => merged.push(range),
        }
    }
    merged
}
