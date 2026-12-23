//! Physical memory map validated from the boot device tree.

use alloc::vec::Vec;
use core::cmp::Ordering;

use super::{DeviceMemoryAllocator, PhysAddr, PhysAddrRange, SupervisorMap};
use crate::{Error, Result};

/// Preserve the distinction between the FDT reservation table and reserved-memory nodes.
#[derive(Clone, Copy)]
pub(crate) enum ReservationKind {
    Header,
    ReservedMemory { no_map: bool },
}

pub(crate) struct MemoryReservation {
    pub range: PhysAddrRange,
    pub kind: ReservationKind,
}

/// Physical RAM, platform reservations, and firmware extent established at boot.
///
/// Contiguous RAM banks are normalized while platform reservations remain
/// separate so firmware growth cannot merge distinct reserved objects.
pub(crate) struct PhysicalMemoryMap {
    firmware_range: PhysAddrRange,
    ram_ranges: Vec<PhysAddrRange>,
    reservations: Vec<MemoryReservation>,
    mapped_rom: Vec<PhysAddrRange>,
}

impl PhysicalMemoryMap {
    pub(crate) fn new(
        firmware_range: PhysAddrRange,
        ram: impl IntoIterator<Item = PhysAddrRange>,
        reservations: Vec<MemoryReservation>,
        mapped_rom: Vec<PhysAddrRange>,
    ) -> Result<Self> {
        let ram_ranges = normalize_ranges(ram, OverlapPolicy::Reject)?;
        for reserved in reservations.iter().map(|r| r.range) {
            for ram in ram_ranges.iter().copied() {
                if ram.overlaps(reserved) && !ram.contains(reserved) {
                    return Err(Error::InvalidParam);
                }
            }
        }

        if !ram_ranges.iter().any(|ram| ram.contains(firmware_range)) {
            return Err(Error::InvalidParam);
        }
        Ok(Self {
            firmware_range,
            ram_ranges,
            reservations,
            mapped_rom,
        })
    }

    pub(crate) fn firmware_range(&self) -> PhysAddrRange {
        self.firmware_range
    }

    pub(crate) fn ram_ranges(&self) -> &[PhysAddrRange] {
        &self.ram_ranges
    }

    pub(crate) fn reservations(&self) -> &[MemoryReservation] {
        &self.reservations
    }

    pub(crate) fn extend_firmware_to(&mut self, end: PhysAddr) -> Result<()> {
        let firmware = PhysAddrRange::new(self.firmware_range.start(), end)?;
        if !self.ram_ranges.iter().any(|ram| ram.contains(firmware)) {
            return Err(Error::Failed);
        }
        let extension = PhysAddrRange::new(self.firmware_range.end(), firmware.end())?;
        if self.reservations.iter().any(|reserved| {
            reserved.range.overlaps(extension) && !reserved.range.contains(firmware)
        }) {
            return Err(Error::Denied);
        }
        self.firmware_range = firmware;
        Ok(())
    }

    /// Derives disjoint candidate ranges, not the ownership of any particular device.
    pub(crate) fn device_memory_allocator(
        &self,
        boot_buffers: impl IntoIterator<Item = PhysAddrRange>,
    ) -> DeviceMemoryAllocator {
        let mut excluded = self.mapped_rom.clone();
        excluded.extend(boot_buffers);
        excluded.push(self.firmware_range);
        excluded.push(PhysAddrRange::from_start_len(PhysAddr::new(0), 1).expect("null byte"));
        let mut no_map = Vec::new();
        for reservation in &self.reservations {
            match reservation.kind {
                ReservationKind::ReservedMemory { no_map: true } => no_map.push(reservation.range),
                _ => excluded.push(reservation.range),
            }
        }

        // Normalize only the candidates, preserving the original reservation boundaries.
        let no_map = normalize_ranges(no_map, OverlapPolicy::Merge)
            .expect("merging non-empty ranges cannot fail");
        let reserved_shmem = no_map
            .iter()
            .flat_map(|range| range.excluding(&excluded))
            .collect();

        excluded.extend_from_slice(&self.ram_ranges);
        excluded.extend(no_map);
        let device_ranges = PhysAddrRange::new(PhysAddr::new(0), PhysAddr::new(usize::MAX))
            .expect("non-empty physical address space")
            .excluding(&excluded);
        DeviceMemoryAllocator::new(device_ranges, reserved_shmem)
    }

    pub(crate) fn supervisor_map(&self, extra_denied: &[PhysAddrRange]) -> Result<SupervisorMap> {
        let mut excluded = Vec::with_capacity(self.reservations.len() + extra_denied.len() + 1);
        excluded.extend(self.reservations.iter().map(|r| r.range));
        excluded.push(self.firmware_range);
        excluded.extend_from_slice(extra_denied);

        let accessible: Vec<_> = self
            .ram_ranges
            .iter()
            .copied()
            .flat_map(|ram| ram.excluding(&excluded))
            .collect();
        if accessible.is_empty() {
            Err(Error::Failed)
        } else {
            let rom = self
                .mapped_rom
                .iter()
                .copied()
                .flat_map(|range| range.excluding(&excluded))
                .collect();
            Ok(SupervisorMap::new(accessible, rom))
        }
    }
}

enum OverlapPolicy {
    Reject,
    Merge,
}

/// Sorts ranges and coalesces adjacent entries under either overlap policy.
fn normalize_ranges(
    ranges: impl IntoIterator<Item = PhysAddrRange>,
    overlap: OverlapPolicy,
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
            Ordering::Greater if matches!(overlap, OverlapPolicy::Reject) => {
                return Err(Error::InvalidParam);
            }
            Ordering::Greater | Ordering::Equal => {
                *previous = PhysAddrRange::new(previous.start(), previous.end().max(range.end()))?;
            }
            Ordering::Less => normalized.push(range),
        }
    }
    Ok(normalized)
}
