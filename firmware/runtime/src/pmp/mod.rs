//! Physical memory protection (PMP) planning, layout publication, and application.

mod hw;

use alloc::vec::Vec;
use csr::standard::isa::privileged::machine::PmpPermission;

use crate::{
    Error, Result,
    irq::DisabledLocalIrqGuard,
    memory::{PhysAddr, PhysAddrRange, PhysicalMemoryMap},
    sync::Once,
};

/// A 4-byte-aligned half-open physical region `[start, end)` representable in PMP.
#[derive(Clone, Copy)]
pub(super) struct PmpRegion {
    pub(super) start: u64,
    pub(super) end: u64,
}

impl PmpRegion {
    const fn from_range(range: PhysAddrRange) -> Self {
        Self {
            start: range.start().as_u64(),
            end: range.end().as_u64(),
        }
    }

    const fn contains_addr(self, addr: u64) -> bool {
        self.start <= addr && addr < self.end
    }

    const fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}

/// Published immutable PMP protection layout shared across every hart.
pub(crate) struct PmpLayout {
    firmware_start: PhysAddr,
    rodata_start: PhysAddr,
    firmware_end: PhysAddr,
    denied: Vec<PmpRegion>,
}

static PMP_LAYOUT: Once<PmpLayout> = Once::new();

impl PmpLayout {
    /// Validates firmware bounds, optional alias mirror, and S/U-mode deny ranges,
    /// returning the immutable [`PmpLayout`] plus native denied ranges for
    /// [`SupervisorMap`](crate::memory::SupervisorMap) exclusion.
    pub(crate) fn plan(
        memory: &PhysicalMemoryMap,
        rodata_start: PhysAddr,
        deny_ranges: &[PhysAddrRange],
        alias_offset: Option<u64>,
    ) -> Result<(Self, Vec<PhysAddrRange>)> {
        let firmware = memory.firmware_range();
        let firmware_start = firmware.start();
        let firmware_end = firmware.end();
        if !firmware_start.is_aligned_to(4)
            || !rodata_start.is_aligned_to(4)
            || !firmware_end.is_aligned_to(4)
            || rodata_start < firmware_start
            || rodata_start > firmware_end
        {
            return Err(Error::InvalidParam);
        }

        let firmware_region = PmpRegion::from_range(firmware);
        let alias = alias_offset
            .map(|offset| resolve_alias(memory, firmware, offset))
            .transpose()?;

        let mut denied = Vec::with_capacity(deny_ranges.len() + usize::from(alias.is_some()));
        let mut native_denied = Vec::with_capacity(denied.capacity());

        if let Some(alias_region) = alias {
            denied.push(alias_region);
            if let (Ok(start), Ok(end)) = (
                PhysAddr::try_from(alias_region.start),
                PhysAddr::try_from(alias_region.end),
            ) {
                native_denied.push(PhysAddrRange::new(start, end)?);
            }
        }

        for &range in deny_ranges {
            let region = validate_deny_range(range, firmware_region, alias)?;
            denied.push(region);
            native_denied.push(range);
        }

        Ok((
            Self {
                firmware_start,
                rodata_start,
                firmware_end,
                denied,
            },
            native_denied,
        ))
    }

    /// Validates hardware PMP capacity on the boot hart, publishes this layout
    /// once, and applies it to the boot hart.
    ///
    /// # Safety
    ///
    /// Run on the coldboot hart in M-mode while owning unlocked PMP entries and
    /// keeping live firmware accesses valid.
    pub(crate) unsafe fn publish(self, irq: &DisabledLocalIrqGuard) -> Result<&'static Self> {
        let needed: usize = 3
            + self
                .denied
                .iter()
                .copied()
                .map(hw::slots_needed)
                .sum::<usize>()
            + 1;
        // SAFETY: Coldboot owns unlocked PMP CSRs with local IRQs masked.
        let available = unsafe { hw::writable_slot_count(irq) };
        if needed > available {
            return Err(Error::Failed);
        }
        let mut published = false;
        let layout = PMP_LAYOUT.call_once(|| {
            published = true;
            self
        });
        if !published {
            return Err(Error::AlreadyAvailable);
        }
        // SAFETY: Entries were validated against hardware capacity on this hart.
        unsafe { layout.apply_current_hart(irq) };
        Ok(layout)
    }

    /// Returns the published PMP layout, if coldboot has finalized PMP.
    pub(crate) fn get() -> Option<&'static Self> {
        PMP_LAYOUT.get()
    }

    /// Reports whether S/U-mode instruction fetch is permitted at `address`.
    pub(crate) fn permits_instruction_fetch(&self, address: PhysAddr) -> bool {
        let addr = address.as_u64();
        let in_firmware = self.firmware_start.as_u64() <= addr && addr < self.firmware_end.as_u64();
        let in_denied = self.denied.iter().any(|region| region.contains_addr(addr));
        !in_firmware && !in_denied
    }

    /// Programs this published layout into the current hart's PMP CSRs.
    ///
    /// # Safety
    ///
    /// Run in M-mode during hart startup with `MPRV` clear while owning the
    /// leading unlocked PMP entries.
    pub(crate) unsafe fn apply_current_hart(&self, irq: &DisabledLocalIrqGuard) {
        use PmpPermission::{None as Deny, R, Rwx};

        let mut writer = hw::PmpWriter::new();
        // SAFETY: Coldboot validated slot capacity and owns these PMP CSRs.
        unsafe {
            writer.set_tor_base(self.firmware_start);
            writer.push_tor(self.rodata_start, R);
            writer.push_tor(self.firmware_end, Deny);
            for &region in &self.denied {
                writer.push_region(region, Deny);
            }
            writer.push_full_space(Rwx);
        }
        writer.finish(irq);
    }
}

fn resolve_alias(
    memory: &PhysicalMemoryMap,
    firmware: PhysAddrRange,
    offset: u64,
) -> Result<PmpRegion> {
    let firmware_ram = memory
        .ram_ranges()
        .iter()
        .copied()
        .find(|ram| ram.contains(firmware))
        .ok_or(Error::InvalidParam)?;
    if !offset.is_power_of_two() || offset < firmware_ram.end().as_u64() {
        return Err(Error::InvalidParam);
    }
    let start = firmware
        .start()
        .as_u64()
        .checked_add(offset)
        .ok_or(Error::InvalidAddress)?;
    let end = firmware
        .end()
        .as_u64()
        .checked_add(offset)
        .ok_or(Error::InvalidAddress)?;
    if end > hw::MAX_PMP_ADDR {
        return Err(Error::InvalidAddress);
    }
    Ok(PmpRegion { start, end })
}

fn validate_deny_range(
    range: PhysAddrRange,
    firmware: PmpRegion,
    alias: Option<PmpRegion>,
) -> Result<PmpRegion> {
    if !range.has_aligned_bounds(4) {
        return Err(Error::InvalidParam);
    }
    let region = PmpRegion::from_range(range);
    if region.end > hw::MAX_PMP_ADDR {
        return Err(Error::InvalidAddress);
    }
    if region.overlaps(firmware) || alias.is_some_and(|alias| region.overlaps(alias)) {
        return Err(Error::InvalidParam);
    }
    Ok(region)
}
