//! Machine timer register operations shared by MTIMER layouts.
//!
//! # References
//!
//! - Specification: [RISC-V ACLINT 1.0](https://github.com/riscvarchive/riscv-aclint/blob/4e570bfd3201f2c09e5afd290b5091526b0f099a/riscv-aclint.adoc) —
//!   MTIME and per-HART MTIMECMP register maps.
//! - Specification: [RISC-V Privileged Architecture](https://docs.riscv.org/reference/isa/priv/machine.html) —
//!   machine timer interrupts and 64-bit MTIMECMP compare registers.
//! - Reference implementation:
//!   [OpenSBI MTIMER accessors](https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/lib/utils/timer/aclint_mtimer.c).

use alloc::{boxed::Box, vec::Vec};
use core::mem::{align_of, size_of};
use runtime::{
    Error, Result,
    hart::HartId,
    memory::{MmioRegion, PhysAddrRange, RegRange},
    timer::TimerDevice,
};

use super::hart_slot::HartSlotMap;

const MTIMECMP_STRIDE: usize = size_of::<u64>();

/// How a machine timer exposes its 64-bit MMIO registers.
#[derive(Clone, Copy)]
pub(crate) enum MmioAccess {
    /// A 64-bit MMIO access on RV64 and two 32-bit words on RV32.
    Native,
    /// Two 32-bit MMIO words on every target.
    Word32,
}

/// A machine timer before register-window acquisition.
pub(crate) struct Desc {
    pub(crate) compare: RegRange,
    pub(crate) time: Option<RegRange>,
    pub(super) hart_slots: HartSlotMap,
    pub(super) access: MmioAccess,
}

/// A machine timer with per-hart compare registers and optional MTIME.
pub(crate) struct Mtimer {
    compare: MmioRegion,
    time: Option<MmioRegion>,
    hart_slots: HartSlotMap,
    access: MmioAccess,
}

impl Mtimer {
    /// Initializes one or more ACLINT MTIMER nodes covering all enabled harts.
    pub(crate) fn init_group(mut timers: Vec<Desc>) -> Result<Box<dyn TimerDevice>> {
        match timers.len() {
            0 => Err(Error::InvalidParam),
            1 => {
                let description = timers.pop().expect("checked single timer");
                if !description.hart_slots.covers_all_enabled() {
                    return Err(Error::InvalidParam);
                }
                Ok(Box::new(Self::init(description)?))
            }
            _ => Ok(Box::new(MultiMtimer::init(timers)?)),
        }
    }

    pub(crate) fn init(description: Desc) -> Result<Self> {
        let compare_size = description
            .hart_slots
            .slot_count()
            .checked_mul(MTIMECMP_STRIDE)
            .ok_or(Error::InvalidAddress)?;
        let compare = description.compare.subrange(0, compare_size)?;
        let compare_alignment = match description.access {
            MmioAccess::Native => align_of::<u64>(),
            MmioAccess::Word32 => align_of::<u32>(),
        };
        if !compare.has_aligned_bounds(compare_alignment) {
            return Err(Error::InvalidParam);
        }
        let time = description
            .time
            .map(|time| {
                let time = time.subrange(0, size_of::<u64>())?;
                if !time.has_aligned_bounds(compare_alignment) {
                    return Err(Error::InvalidParam);
                }
                MmioRegion::acquire(time)
            })
            .transpose()?;
        Ok(Self {
            compare: MmioRegion::acquire(compare)?,
            time,
            hart_slots: description.hart_slots,
            access: description.access,
        })
    }

    fn write_compare_words(&self, offset: usize, value: u64) -> Result<()> {
        self.compare.write(offset, u32::MAX.to_le())?;
        self.compare.write(
            offset + size_of::<u32>(),
            ((value >> u32::BITS) as u32).to_le(),
        )?;
        self.compare.write(offset, (value as u32).to_le())?;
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
}

impl TimerDevice for Mtimer {
    fn set_compare(&self, hart: HartId, deadline: u64) -> Result<()> {
        let offset = self.hart_slots.offset(hart, MTIMECMP_STRIDE)?;
        match self.access {
            MmioAccess::Native => {
                #[cfg(target_pointer_width = "64")]
                self.compare.write(offset, deadline.to_le())?;
                #[cfg(target_pointer_width = "32")]
                self.write_compare_words(offset, deadline)?;
            }
            MmioAccess::Word32 => self.write_compare_words(offset, deadline)?,
        }
        Ok(())
    }

    fn read_time(&self) -> Result<Option<u64>> {
        let Some(time) = &self.time else {
            return Ok(None);
        };
        let value = match self.access {
            MmioAccess::Native => {
                #[cfg(target_pointer_width = "64")]
                {
                    u64::from_le(time.read::<u64>(0)?)
                }
                #[cfg(target_pointer_width = "32")]
                {
                    Self::read_time_words(time)?
                }
            }
            MmioAccess::Word32 => Self::read_time_words(time)?,
        };
        Ok(Some(value))
    }
}

/// Composite machine timer aggregating multiple disjoint cluster MTIMER nodes.
///
/// All member nodes must either omit `mtime` (relying on the architectural
/// `time` CSR) or share a single synchronized `mtime` counter window.
struct MultiMtimer {
    timers: Box<[Mtimer]>,
    hart_timer: Box<[usize]>,
    time_owner: Option<usize>,
}

impl MultiMtimer {
    fn init(descriptions: Vec<Desc>) -> Result<Self> {
        let harts: Vec<HartId> = HartId::all().collect();
        let time_windows: Vec<Option<PhysAddrRange>> = descriptions
            .iter()
            .map(|desc| {
                desc.time
                    .map(|time| time.subrange(0, size_of::<u64>()).map(RegRange::as_range))
                    .transpose()
            })
            .collect::<Result<_>>()?;
        let plan = plan_timer_group(
            harts.len(),
            descriptions.len(),
            |node_idx, hart_idx| {
                descriptions[node_idx]
                    .hart_slots
                    .get(harts[hart_idx])
                    .is_some()
            },
            &time_windows,
        )?;
        let time_owner = plan.shared_time_owner;

        let mut timers = Vec::with_capacity(descriptions.len());
        for (idx, mut desc) in descriptions.into_iter().enumerate() {
            if time_owner != Some(idx) {
                desc.time = None;
            }
            timers.push(Mtimer::init(desc)?);
        }
        Ok(Self {
            timers: timers.into_boxed_slice(),
            hart_timer: plan.hart_timer,
            time_owner,
        })
    }
}

impl TimerDevice for MultiMtimer {
    fn set_compare(&self, hart: HartId, deadline: u64) -> Result<()> {
        let timer_idx = self
            .hart_timer
            .get(hart.index())
            .copied()
            .ok_or(Error::InvalidParam)?;
        self.timers[timer_idx].set_compare(hart, deadline)
    }

    /// Reads the single shared `mtime` counter when one node exposes it.
    fn read_time(&self) -> Result<Option<u64>> {
        match self.time_owner {
            Some(owner) => self.timers[owner].read_time(),
            None => Ok(None),
        }
    }
}

struct TimerGroupPlan {
    hart_timer: Box<[usize]>,
    shared_time_owner: Option<usize>,
}

fn plan_timer_group(
    hart_count: usize,
    node_count: usize,
    node_covers_hart: impl Fn(usize, usize) -> bool,
    time_windows: &[Option<PhysAddrRange>],
) -> Result<TimerGroupPlan> {
    if hart_count == 0 || node_count == 0 || time_windows.len() != node_count {
        return Err(Error::InvalidParam);
    }

    let mut hart_timer = Vec::with_capacity(hart_count);
    for hart_idx in 0..hart_count {
        let mut owner = None;
        for node_idx in 0..node_count {
            if node_covers_hart(node_idx, hart_idx) && owner.replace(node_idx).is_some() {
                return Err(Error::InvalidParam);
            }
        }
        hart_timer.push(owner.ok_or(Error::InvalidParam)?);
    }

    let mut shared_time: Option<(usize, PhysAddrRange)> = None;
    for (node_idx, &window) in time_windows.iter().enumerate() {
        let Some(window) = window else {
            continue;
        };
        match shared_time {
            None => shared_time = Some((node_idx, window)),
            Some((_, expected)) if expected == window => {}
            Some(_) => return Err(Error::InvalidParam),
        }
    }

    Ok(TimerGroupPlan {
        hart_timer: hart_timer.into_boxed_slice(),
        shared_time_owner: shared_time.map(|(owner, _)| owner),
    })
}
