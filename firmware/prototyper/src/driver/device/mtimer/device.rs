//! Shared machine timer MMIO operations.

use alloc::{boxed::Box, vec::Vec};
use core::mem::{align_of, size_of};
use runtime::{
    Error, Result,
    hart::HartId,
    memory::{MemoryRegistry, MmioRegion, PhysAddrRange},
    timer::{self, TimerDevice},
};

use super::super::hart_slot::HartSlotMap;
use super::description::{CompareAccess, Desc};

const MTIMECMP_STRIDE: usize = size_of::<u64>();

/// A machine timer with per-hart compare registers and optional MTIME.
pub(in crate::driver) struct Mtimer {
    compare: MmioRegion,
    time: Option<MmioRegion>,
    hart_slots: HartSlotMap,
    access: CompareAccess,
}

impl Mtimer {
    pub(in crate::driver) fn init(description: Desc, memory: &mut MemoryRegistry) -> Result<Self> {
        let compare_size = description
            .hart_slots
            .count()
            .checked_mul(MTIMECMP_STRIDE)
            .ok_or(Error::Overflow)?;
        let compare = description.compare.subrange(0, compare_size)?;
        let compare_alignment = match description.access {
            CompareAccess::Native => align_of::<u64>(),
            CompareAccess::TwoWords => align_of::<u32>(),
        };
        if !compare.has_aligned_bounds(compare_alignment) {
            return Err(Error::InvalidArgs);
        }
        let time = description
            .time
            .map(|time| {
                let time = time.subrange(0, size_of::<u64>())?;
                if !time.has_aligned_bounds(compare_alignment) {
                    return Err(Error::InvalidArgs);
                }
                memory.acquire(time)
            })
            .transpose()?;
        Ok(Self {
            compare: memory.acquire(compare)?,
            time,
            hart_slots: description.hart_slots,
            access: description.access,
        })
    }

    fn write_compare_words(&self, offset: usize, value: u64) -> Result<()> {
        self.compare.write(offset, u32::MAX)?;
        self.compare
            .write(offset + size_of::<u32>(), (value >> u32::BITS) as u32)?;
        self.compare.write(offset, value as u32)?;
        Ok(())
    }

    fn read_time_words(time: &MmioRegion) -> Result<u64> {
        loop {
            let high = u32::from_le(time.read::<u32>(size_of::<u32>())?);
            let low = u32::from_le(time.read::<u32>(0)?);
            if high == u32::from_le(time.read::<u32>(size_of::<u32>())?) {
                return Ok((u64::from(high) << 32) | u64::from(low));
            }
        }
    }

    fn read_time_counter(&self) -> Result<Option<u64>> {
        let Some(time) = &self.time else {
            return Ok(None);
        };
        let value = match self.access {
            CompareAccess::Native => {
                #[cfg(target_pointer_width = "64")]
                {
                    u64::from_le(time.read::<u64>(0)?)
                }
                #[cfg(target_pointer_width = "32")]
                {
                    Self::read_time_words(time)?
                }
            }
            CompareAccess::TwoWords => Self::read_time_words(time)?,
        };
        Ok(Some(value))
    }
}

impl TimerDevice for Mtimer {
    fn set_compare(&self, hart: HartId, deadline: u64) -> Result<()> {
        let offset = self.hart_slots.offset(hart, MTIMECMP_STRIDE)?;
        match self.access {
            CompareAccess::Native => {
                #[cfg(target_pointer_width = "64")]
                self.compare.write(offset, deadline.to_le())?;
                #[cfg(target_pointer_width = "32")]
                self.write_compare_words(offset, deadline)?;
            }
            CompareAccess::TwoWords => self.write_compare_words(offset, deadline)?,
        }
        Ok(())
    }

    fn read_time(&self) -> Result<Option<u64>> {
        self.read_time_counter()
    }
}

/// Composite machine timer aggregating multiple disjoint cluster MTIMER nodes.
///
/// All member nodes must either omit `mtime` (relying on the architectural
/// `time` CSR) or share a single synchronized `mtime` counter window.
pub(in crate::driver) struct MultiMtimer {
    timers: Box<[Mtimer]>,
    hart_timer: Box<[usize]>,
}

impl MultiMtimer {
    pub(in crate::driver) fn init(
        descriptions: Vec<Desc>,
        memory: &mut MemoryRegistry,
    ) -> Result<Self> {
        let hart_count = HartId::count();
        let harts: Vec<HartId> = HartId::all().collect();
        let node_times = descriptions
            .iter()
            .map(|desc| {
                desc.time
                    .map(|time| {
                        let window = time.subrange(0, size_of::<u64>())?;
                        PhysAddrRange::from_start_len(window.start(), size_of::<u64>())
                    })
                    .transpose()
            })
            .collect::<Result<Vec<_>>>()?;

        let plan = timer::plan_timer_group(
            hart_count,
            descriptions.len(),
            |timer_idx, hart_idx| {
                descriptions[timer_idx]
                    .hart_slots
                    .get(harts[hart_idx])
                    .is_some()
            },
            &node_times,
        )?;

        let mut timers = Vec::with_capacity(descriptions.len());
        for (idx, mut desc) in descriptions.into_iter().enumerate() {
            if plan.shared_time_owner != Some(idx) {
                desc.time = None;
            }
            timers.push(Mtimer::init(desc, memory)?);
        }
        Ok(Self {
            timers: timers.into_boxed_slice(),
            hart_timer: plan.hart_timer,
        })
    }
}

impl TimerDevice for MultiMtimer {
    fn set_compare(&self, hart: HartId, deadline: u64) -> Result<()> {
        let timer_idx = self
            .hart_timer
            .get(hart.index())
            .copied()
            .ok_or(Error::InvalidArgs)?;
        self.timers[timer_idx].set_compare(hart, deadline)
    }

    /// Reads the single shared `mtime` counter when one node exposes it.
    fn read_time(&self) -> Result<Option<u64>> {
        for timer in &self.timers {
            if let Some(time) = timer.read_time()? {
                return Ok(Some(time));
            }
        }
        Ok(None)
    }
}
