//! Physical memory protection (PMP) planning, layout publication, and application.

mod hw;

use alloc::vec::Vec;
use csr::standard::isa::privileged::machine::PmpPermission;

use crate::{
    Error, Result, instruction,
    irq::DisabledLocalIrqGuard,
    memory::{PhysAddr, PhysAddrRange, PhysicalMemoryMap},
    sync::Once,
};

/// A 4-byte-aligned half-open physical region `[start, end)` representable in PMP.
#[derive(Clone, Copy)]
struct PmpRegion {
    start: u64,
    end: u64,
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

    /// Validates this hart's PMP capabilities, applies the layout, and publishes it once.
    ///
    /// # Safety
    ///
    /// Run on the coldboot hart under the startup and failure requirements of
    /// [`Self::apply_current_hart`].
    pub(crate) unsafe fn publish(self, irq: &DisabledLocalIrqGuard) -> Result<&'static Self> {
        PMP_LAYOUT.try_init_with(|| {
            // SAFETY: The caller establishes coldboot PMP ownership and keeps
            // trap recovery active while this hart probes and applies its layout.
            unsafe { self.apply_current_hart(irq)? };
            Ok(self)
        })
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

    /// Validates and programs this layout into the current hart's PMP CSRs.
    ///
    /// # Safety
    ///
    /// Run in M-mode with trap recovery installed, `MPRV` clear and local IRQs
    /// masked. Own the leading entries needed by this layout and any dependent
    /// TOR boundary. Keep live firmware accesses valid throughout programming
    /// and error handling. A failure can leave a partially installed layout;
    /// stop this hart without entering a lower privilege mode.
    pub(crate) unsafe fn apply_current_hart(&self, irq: &DisabledLocalIrqGuard) -> Result<()> {
        // SAFETY: The caller owns the PMP prefix for this hart's startup.
        let result = unsafe { self.program() };
        // Even a failed probe or a partially installed layout can modify PMP.
        instruction::synchronize_translations(irq);
        result
    }

    /// # Safety
    ///
    /// Uphold [`Self::apply_current_hart`]'s contract and synchronize translations
    /// before handling the result, including on error.
    unsafe fn program(&self) -> Result<()> {
        use PmpPermission::{None as Deny, R, Rwx};

        // SAFETY: Startup owns this hart's entries and dependent TOR bounds.
        // Stop at the first error so only a verified prefix precedes the catch-all.
        unsafe {
            let mut writer = hw::PmpWriter::probe()?;
            writer.set_tor_base(self.firmware_start)?;
            writer.write_tor(self.rodata_start, R)?;
            writer.write_tor(self.firmware_end, Deny)?;
            for &region in &self.denied {
                writer.write_region(region, Deny)?;
            }
            writer.write_full_space(Rwx)
        }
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
