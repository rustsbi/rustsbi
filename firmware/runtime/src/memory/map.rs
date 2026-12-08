//! Physical memory map validated from the boot device tree.

use alloc::vec::Vec;
use core::cmp::Ordering;

use super::{PhysAddr, PhysAddrRange, SupervisorMap};
use crate::{Error, Result};

/// Physical RAM, platform reservations, and firmware extent established at boot.
///
/// Contiguous RAM banks are normalized while platform reservations remain
/// separate so firmware growth cannot merge distinct reserved objects.
pub(crate) struct PhysicalMemoryMap {
    firmware_range: PhysAddrRange,
    ram_ranges: Vec<PhysAddrRange>,
    reserved_ranges: Vec<PhysAddrRange>,
}

impl PhysicalMemoryMap {
    pub(crate) fn new(
        firmware_range: PhysAddrRange,
        ram: impl IntoIterator<Item = PhysAddrRange>,
        reserved: impl IntoIterator<Item = PhysAddrRange>,
    ) -> Result<Self> {
        let ram_ranges = normalize_ram_ranges(ram)?;
        let reserved_ranges: Vec<_> = reserved.into_iter().collect();
        for reserved in reserved_ranges.iter().copied() {
            for ram in ram_ranges.iter().copied() {
                if ram.overlaps(reserved) && !ram.contains(reserved) {
                    return Err(Error::InvalidArgs);
                }
            }
        }

        if !ram_ranges.iter().any(|ram| ram.contains(firmware_range)) {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            firmware_range,
            ram_ranges,
            reserved_ranges,
        })
    }

    pub(crate) fn firmware_range(&self) -> PhysAddrRange {
        self.firmware_range
    }

    /// Whether an existing platform reservation covers the entire firmware.
    pub(crate) fn firmware_is_reserved(&self) -> bool {
        self.reserved_ranges
            .iter()
            .any(|range| range.contains(self.firmware_range))
    }

    pub(crate) fn ram_ranges(&self) -> &[PhysAddrRange] {
        &self.ram_ranges
    }

    pub(crate) fn extend_firmware_to(&mut self, end: PhysAddr) -> Result<()> {
        let firmware = PhysAddrRange::new(self.firmware_range.start(), end)?;
        if !self.ram_ranges.iter().any(|ram| ram.contains(firmware)) {
            return Err(Error::NotEnoughResources);
        }
        let extension = PhysAddrRange::new(self.firmware_range.end(), firmware.end())?;
        if self
            .reserved_ranges
            .iter()
            .any(|reserved| reserved.overlaps(extension) && !reserved.contains(firmware))
        {
            return Err(Error::AccessDenied);
        }
        self.firmware_range = firmware;
        Ok(())
    }

    /// Returns all non-null physical address ranges outside RAM, reserved
    /// memory, and `extra_excluded` (such as mapped ROM and boot handoff buffers).
    pub(crate) fn available_mmio_space(
        &self,
        extra_excluded: &[PhysAddrRange],
    ) -> Vec<PhysAddrRange> {
        let mut excluded = Vec::with_capacity(
            self.ram_ranges.len() + self.reserved_ranges.len() + extra_excluded.len(),
        );
        excluded.extend_from_slice(&self.ram_ranges);
        excluded.extend_from_slice(&self.reserved_ranges);
        excluded.extend_from_slice(extra_excluded);
        // Exclude address 0 (null pointer) and keep half-open upper bound representable.
        PhysAddrRange::new(PhysAddr::new(1), PhysAddr::new(usize::MAX))
            .expect("non-empty physical address space")
            .excluding(&excluded)
    }

    pub(crate) fn supervisor_map(
        &self,
        rom: Vec<PhysAddrRange>,
        extra_denied: &[PhysAddrRange],
    ) -> Result<SupervisorMap> {
        let mut excluded = Vec::with_capacity(self.reserved_ranges.len() + extra_denied.len() + 1);
        excluded.extend_from_slice(&self.reserved_ranges);
        excluded.push(self.firmware_range);
        excluded.extend_from_slice(extra_denied);

        let accessible: Vec<_> = self
            .ram_ranges
            .iter()
            .copied()
            .flat_map(|ram| ram.excluding(&excluded))
            .collect();
        if accessible.is_empty() {
            Err(Error::NotEnoughResources)
        } else {
            let rom = rom
                .into_iter()
                .flat_map(|range| range.excluding(&excluded))
                .collect();
            Ok(SupervisorMap::new(accessible, rom))
        }
    }
}

fn normalize_ram_ranges(
    ranges: impl IntoIterator<Item = PhysAddrRange>,
) -> Result<Vec<PhysAddrRange>> {
    let mut ranges: Vec<_> = ranges.into_iter().collect();
    ranges.sort_unstable_by_key(|range| range.start());
    let mut normalized: Vec<PhysAddrRange> = Vec::new();

    for range in ranges {
        let Some(previous) = normalized.last_mut() else {
            normalized.push(range);
            continue;
        };
        match previous.end().cmp(&range.start()) {
            Ordering::Greater => return Err(Error::InvalidArgs),
            Ordering::Equal => *previous = PhysAddrRange::new(previous.start(), range.end())?,
            Ordering::Less => normalized.push(range),
        }
    }
    Ok(normalized)
}
