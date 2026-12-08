//! Bounded access to supervisor-accessible RAM and entry-address validation.

use alloc::vec::Vec;

use super::{PhysAddr, PhysAddrRange};
use crate::{Error, Result, sync::Once};

/// Runtime-private physical partition of supervisor-accessible RAM and mapped ROM.
///
/// Published once by coldboot after PMP configuration and immutable thereafter.
pub(crate) struct SupervisorMap {
    ram: Vec<PhysAddrRange>,
    rom: Vec<PhysAddrRange>,
}

impl SupervisorMap {
    pub(crate) fn new(ram: Vec<PhysAddrRange>, rom: Vec<PhysAddrRange>) -> Self {
        Self { ram, rom }
    }

    /// Publishes this immutable supervisor RAM/ROM partition once during coldboot.
    pub(crate) fn publish(self) -> Result<()> {
        let mut published = false;
        SUPERVISOR_MAP.call_once(|| {
            published = true;
            self
        });
        published.then_some(()).ok_or(Error::AlreadyInitialized)
    }

    /// Returns the published supervisor RAM/ROM partition.
    pub(crate) fn get() -> Result<&'static Self> {
        SUPERVISOR_MAP.get().ok_or(Error::NotReady)
    }

    /// Reports whether the entire range lies in one unreserved supervisor RAM bank.
    pub(crate) fn contains_ram(&self, range: PhysAddrRange) -> bool {
        self.ram.iter().copied().any(|bank| bank.contains(range))
    }

    /// Reports whether the entire range lies in one unreserved RAM or CPU-mapped ROM bank.
    pub(crate) fn contains_executable(&self, range: PhysAddrRange) -> bool {
        self.ram
            .iter()
            .chain(&self.rom)
            .any(|bank| bank.contains(range))
    }

    /// Validates that `address` is a permitted S-mode instruction-fetch entry point.
    ///
    /// Checks architectural 2-byte minimum alignment, containment in published
    /// supervisor RAM or CPU-mapped ROM, and PMP execute permission.
    pub(crate) fn validate_entry(
        &self,
        address: PhysAddr,
        pmp: &crate::pmp::PmpLayout,
    ) -> Result<()> {
        if !address.is_aligned_to(2) {
            return Err(Error::InvalidArgs);
        }
        let range = PhysAddrRange::from_start_len(address, 2).map_err(|_| Error::InvalidArgs)?;
        (self.contains_executable(range) && pmp.permits_instruction_fetch(address))
            .then_some(())
            .ok_or(Error::AccessDenied)
    }
}

static SUPERVISOR_MAP: Once<SupervisorMap> = Once::new();

/// Reads one byte from ordinary RAM outside firmware-owned Rust allocations.
///
/// # Safety
///
/// `address` must refer to readable physical RAM outside live Rust allocations.
#[inline(always)]
unsafe fn read_external_byte(address: usize) -> u8 {
    let byte: u8;
    // SAFETY: Inline `lbu` bypasses Rust's non-atomic memory-model assumptions
    // for external RAM shared with S-mode or concurrent harts.
    unsafe {
        core::arch::asm!(
            "lbu {byte}, 0({addr})",
            addr = in(reg) address,
            byte = out(reg) byte,
            options(nostack, preserves_flags),
        );
    }
    byte
}

/// Writes one byte to ordinary RAM outside firmware-owned Rust allocations.
///
/// # Safety
///
/// `address` must refer to writable physical RAM outside live Rust allocations.
#[inline(always)]
pub(crate) unsafe fn write_external_byte(address: usize, byte: u8) {
    // SAFETY: Inline `sb` bypasses Rust's non-atomic memory-model assumptions
    // for external RAM outside firmware-owned allocations.
    unsafe {
        core::arch::asm!(
            "sb {byte}, 0({addr})",
            addr = in(reg) address,
            byte = in(reg) byte,
            options(nostack, preserves_flags),
        );
    }
}

/// A validated physical RAM region accessible to supervisor mode.
///
/// Every instance covers a physical range confined to one unreserved supervisor
/// RAM bank (excluding firmware, platform reservations, firmware alias, and
/// PMP-denied ranges). Transfers use byte-wise assembly loads/stores so
/// external RAM is never referenced as a Rust slice and multiple harts can
/// access supervisor memory without global lock contention.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SupervisorRam {
    range: PhysAddrRange,
}

impl SupervisorRam {
    /// Validates that `range` lies completely within one supervisor RAM bank
    /// and returns a bounded access capability.
    ///
    /// Returns [`Error::InvalidState`] before coldboot publishes the partition and
    /// [`Error::InvalidAddress`] when `range` lies outside supervisor RAM.
    pub fn validate(range: PhysAddrRange) -> Result<Self> {
        let map = SupervisorMap::get()?;
        map.contains_ram(range)
            .then_some(Self { range })
            .ok_or(Error::AccessDenied)
    }

    /// Returns the physical-address range covered by this region.
    #[inline]
    pub const fn range(self) -> PhysAddrRange {
        self.range
    }

    /// Returns a validated subwindow starting `offset` bytes from the base.
    pub fn slice(self, offset: usize, len: usize) -> Result<Self> {
        Ok(Self {
            range: self.range.subrange(offset, len)?,
        })
    }

    #[inline]
    fn checked_start(self, offset: usize, len: usize) -> Result<Option<PhysAddr>> {
        if len == 0 {
            return (offset <= self.range.size())
                .then_some(None)
                .ok_or(Error::InvalidArgs);
        }
        Ok(Some(self.range.subrange(offset, len)?.start()))
    }

    /// Copies `output.len()` bytes starting at `offset` into `output`.
    pub fn read_bytes(self, offset: usize, output: &mut [u8]) -> Result<()> {
        let Some(start) = self.checked_start(offset, output.len())? else {
            return Ok(());
        };
        let base = start.as_usize();
        for (index, byte) in output.iter_mut().enumerate() {
            // SAFETY: `SupervisorRam::validate` confined `self.range` to registered
            // supervisor RAM outside firmware-owned Rust allocations.
            *byte = unsafe { read_external_byte(base + index) };
        }
        Ok(())
    }

    /// Copies `input` into this region starting at `offset`.
    pub fn write_bytes(self, offset: usize, input: &[u8]) -> Result<()> {
        let Some(start) = self.checked_start(offset, input.len())? else {
            return Ok(());
        };
        let base = start.as_usize();
        for (index, byte) in input.iter().copied().enumerate() {
            // SAFETY: `SupervisorRam::validate` confined `self.range` to registered
            // supervisor RAM outside firmware-owned Rust allocations.
            unsafe { write_external_byte(base + index, byte) };
        }
        Ok(())
    }

    /// Fills `len` bytes starting at `offset` with zero.
    pub fn fill_zeros(self, offset: usize, len: usize) -> Result<()> {
        let Some(start) = self.checked_start(offset, len)? else {
            return Ok(());
        };
        let base = start.as_usize();
        for index in 0..len {
            // SAFETY: `SupervisorRam::validate` confined `self.range` to registered
            // supervisor RAM outside firmware-owned Rust allocations.
            unsafe { write_external_byte(base + index, 0) };
        }
        Ok(())
    }
}

/// Legacy supervisor memory handle retained until coldboot migrates to [`SupervisorRam`].
pub struct SupervisorMemory {
    regions: Vec<PhysAddrRange>,
    rom: Vec<PhysAddrRange>,
}

impl SupervisorMemory {
    pub(crate) fn new(regions: Vec<PhysAddrRange>, rom: Vec<PhysAddrRange>) -> Self {
        Self { regions, rom }
    }

    /// Reports whether the entire span lies in one unreserved RAM or CPU-mapped ROM range.
    pub fn contains_entry(&self, range: PhysAddrRange) -> bool {
        self.regions
            .iter()
            .chain(&self.rom)
            .any(|bank| bank.contains(range))
    }

    /// Checks that `range` lies in one available RAM region.
    pub fn check_range(&self, range: PhysAddrRange) -> Result<()> {
        if self
            .regions
            .iter()
            .copied()
            .any(|available| available.contains(range))
        {
            Ok(())
        } else {
            Err(Error::InvalidArgs)
        }
    }

    fn check_access(&self, start: PhysAddr, len: usize) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        self.check_range(PhysAddrRange::from_start_len(start, len)?)
    }

    /// Copies `output.len()` bytes from registered RAM into `output`.
    pub fn read(&self, start: PhysAddr, output: &mut [u8]) -> Result<()> {
        self.check_access(start, output.len())?;
        for (offset, byte) in output.iter_mut().enumerate() {
            // SAFETY: `check_access` confined this byte to registered RAM.
            *byte = unsafe { read_external_byte(start.as_usize() + offset) };
        }
        Ok(())
    }

    /// Copies `input` into registered RAM starting at `start`.
    pub fn write(&self, start: PhysAddr, input: &[u8]) -> Result<()> {
        self.check_access(start, input.len())?;
        for (offset, byte) in input.iter().copied().enumerate() {
            // SAFETY: `check_access` confined this byte to registered RAM.
            unsafe { write_external_byte(start.as_usize() + offset, byte) };
        }
        Ok(())
    }

    /// Fills a registered RAM range with zero bytes.
    pub fn fill_zeros(&self, start: PhysAddr, len: usize) -> Result<()> {
        self.check_access(start, len)?;
        for offset in 0..len {
            // SAFETY: `check_access` confined this byte to registered RAM.
            unsafe { write_external_byte(start.as_usize() + offset, 0) };
        }
        Ok(())
    }
}
