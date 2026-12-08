//! Physical memory protection (PMP) planning, layout publication, and application.

mod hw;

use alloc::vec::Vec;
use csr::standard::isa::privileged::machine;
pub use machine::{PmpEntry, PmpPermission, PmpRange, read_pmpaddr as read_addr};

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
            return Err(Error::InvalidArgs);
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
            return Err(Error::NotEnoughResources);
        }
        let mut published = false;
        let layout = PMP_LAYOUT.call_once(|| {
            published = true;
            self
        });
        if !published {
            return Err(Error::AlreadyInitialized);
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
        .ok_or(Error::InvalidArgs)?;
    if !offset.is_power_of_two() || offset < firmware_ram.end().as_u64() {
        return Err(Error::InvalidArgs);
    }
    let start = firmware
        .start()
        .as_u64()
        .checked_add(offset)
        .ok_or(Error::Overflow)?;
    let end = firmware
        .end()
        .as_u64()
        .checked_add(offset)
        .ok_or(Error::Overflow)?;
    if end > hw::MAX_PMP_ADDR {
        return Err(Error::Overflow);
    }
    Ok(PmpRegion { start, end })
}

fn validate_deny_range(
    range: PhysAddrRange,
    firmware: PmpRegion,
    alias: Option<PmpRegion>,
) -> Result<PmpRegion> {
    if !range.has_aligned_bounds(4) {
        return Err(Error::InvalidArgs);
    }
    let region = PmpRegion::from_range(range);
    if region.end > hw::MAX_PMP_ADDR {
        return Err(Error::Overflow);
    }
    if region.overlaps(firmware) || alias.is_some_and(|alias| region.overlaps(alias)) {
        return Err(Error::InvalidArgs);
    }
    Ok(region)
}

/// Legacy NAPOT region retained until board/boot migrate to [`PmpLayout`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PmpNapotRegion {
    base: u64,
    size: u64,
    encoded_address: usize,
}

impl PmpNapotRegion {
    /// Creates a NAPOT region when `size >= 8`, `size` is a power of two, and aligned.
    pub fn new(base: u64, size: u64) -> Option<Self> {
        if size < 8 || !size.is_power_of_two() || (base & (size - 1)) != 0 {
            return None;
        }
        let end = base.checked_add(size)?;
        if end > hw::MAX_PMP_ADDR {
            return None;
        }
        let encoded = (base >> 2) | ((size >> 3) - 1);
        let encoded_address = usize::try_from(encoded).ok()?;
        Some(Self {
            base,
            size,
            encoded_address,
        })
    }

    /// Creates a NAPOT region covering every range in `windows`.
    pub fn coalesce_containing(base: u64, size: u64, windows: &[PhysAddrRange]) -> Option<Self> {
        if windows.is_empty() {
            return None;
        }
        let region = Self::new(base, size)?;
        let region_end = base.checked_add(size)?;
        for window in windows {
            let start = window.start().as_usize() as u64;
            let end = window.end().as_usize() as u64;
            if start < base || end > region_end {
                return None;
            }
        }
        Some(region)
    }

    /// Physical start address of the region.
    pub const fn base(self) -> u64 {
        self.base
    }

    /// Byte length of the region.
    pub const fn size(self) -> u64 {
        self.size
    }

    /// Encoded `pmpaddr` value for `PmpRange::Napot`.
    pub const fn encoded_address(self) -> usize {
        self.encoded_address
    }
}

const fn cfg_location(index: u8) -> (u8, usize) {
    let slot = index % size_of::<usize>() as u8;
    let cfg_reg = (index - slot) / 4;
    (cfg_reg, slot as usize)
}

/// Legacy PMP entry writer retained until boot migrates to [`PmpLayout`].
///
/// # Safety
///
/// Caller must run in M-mode, own PMP CSRs, and synchronize translations afterward.
pub unsafe fn write_entry(index: u8, entry: PmpEntry, addr: usize) -> bool {
    let (cfg_reg, slot) = cfg_location(index);
    let Some(current) = machine::read_pmpcfg(cfg_reg) else {
        return false;
    };
    unsafe {
        if !machine::write_pmpaddr(index, addr) {
            return false;
        }
        let shift = slot * 8;
        let updated = (current & !(0xffusize << shift)) | ((entry.bits() as usize) << shift);
        machine::write_pmpcfg(cfg_reg, updated)
    }
}

/// Legacy PMP entry reader retained until boot migrates to [`PmpLayout`].
pub fn read_entry(index: u8) -> Option<(PmpEntry, usize)> {
    let (cfg_reg, slot) = cfg_location(index);
    let word = machine::read_pmpcfg(cfg_reg)?;
    let addr = machine::read_pmpaddr(index)?;
    let entry = PmpEntry::from_bits_truncate((word >> (slot * 8)) as u8);
    Some((entry, addr))
}
