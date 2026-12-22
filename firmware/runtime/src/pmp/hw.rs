//! Startup-only PMP probing and programming. Probed slots are overwritten, not restored.
//!
//! See the [RISC-V PMP specification](https://docs.riscv.org/reference/isa/v20260120/priv/machine.html#pmp).

use core::mem::size_of;

use csr::{
    Read,
    standard::isa::privileged::machine::{self, PmpEntry, PmpPermission, PmpRange},
};

use super::PmpRegion;
use crate::{Error, Result, memory::PhysAddr};

/// Exclusive architectural physical address limit (RV32: 34 bits, RV64: 56 bits).
pub(super) const MAX_PMP_ADDR: u64 = if usize::BITS == 32 { 1 << 34 } else { 1 << 56 };
const PMP_ADDR_MASK: usize = ((MAX_PMP_ADDR - 1) >> 2) as usize;
const MAX_SLOTS: u8 = 64;

/// Read a locked, read-only NAPOT window under startup trap recovery.
pub(super) unsafe fn locked_window(index: u8) -> Result<Option<PmpRegion>> {
    if index >= MAX_SLOTS {
        return Err(Error::NotSupported);
    }
    // SAFETY: The caller runs in M-mode with CSR recovery installed.
    let entry = unsafe { read_cfg(index)? };
    if !entry.locked {
        return Ok(None);
    }
    if entry.range != PmpRange::Napot || entry.permission != PmpPermission::R {
        return Err(Error::NotSupported);
    }
    // SAFETY: This entry is locked and its address is immutable.
    let addr = unsafe { read_addr(index)? } as u64;
    // NAPOT encodes size / 8 - 1 in the low bits of the shifted base.
    if addr >= MAX_PMP_ADDR >> 2 {
        return Err(Error::InvalidAddress);
    }
    let start = (addr & (addr + 1)) << 2;
    let end = start + (8 << addr.trailing_ones());
    if end > MAX_PMP_ADDR {
        return Err(Error::InvalidAddress);
    }
    Ok(Some(PmpRegion { start, end }))
}

/// Limits derived from this hart's first writable PMP address register.
pub(super) struct PmpCapabilities {
    grain_bytes: u64,
    addr_mask: usize,
    napot_read_mask: usize,
}

impl PmpCapabilities {
    /// Takes over the first writable entry to determine address width, grain, and NAPOT readback mask.
    ///
    /// # Safety
    ///
    /// Uphold [`super::PmpLayout::apply_current_hart`]'s startup contract through
    /// programming and the final translation synchronization, even on error.
    pub(super) unsafe fn probe(locked: &[PmpRegion]) -> Result<Self> {
        // SAFETY: Startup installed machine trap recovery. An absent mseccfg
        // traps; MML and MMWP would invalidate our base-PMP access assumptions.
        if unsafe { machine::Mseccfg::try_read() }
            .is_ok_and(|cfg| cfg.get(machine::Mseccfg::MML) || cfg.get(machine::Mseccfg::MMWP))
        {
            return Err(Error::NotSupported);
        }

        // SAFETY: Startup owns this hart. Its immutable prefix must match
        // the windows checked against the memory map during coldboot.
        let first = locked.len() as u8;
        for (index, &window) in locked.iter().enumerate() {
            if unsafe { locked_window(index as u8)? } != Some(window) {
                return Err(Error::NotSupported);
            }
        }
        // SAFETY: probe_slot checks both the lock and a locked TOR successor.
        let off_mask = unsafe { probe_slot(first)? };
        let (off_g, addr_mask) = Self::addr_mask_from_off(off_mask)?;
        // SAFETY: The first writable slot is owned and unlocked; MML/MMWP/MPRV are clear so a
        // temporary unlocked NAPOT entry does not restrict M-mode accesses.
        let napot_mask = unsafe { probe_napot_slot(first, addr_mask)? };
        Self::from_probe_masks(off_g, addr_mask, napot_mask)
    }

    fn addr_mask_from_off(off_mask: usize) -> Result<(u32, usize)> {
        if off_mask == 0 {
            return Err(Error::NotSupported);
        }
        // OFF masks the low G bits. NAPOT can use the entire implemented width.
        let off_g = off_mask.trailing_zeros();
        let addr_mask = off_mask | ((1usize << off_g) - 1);
        if addr_mask & addr_mask.wrapping_add(1) != 0 || addr_mask > PMP_ADDR_MASK {
            return Err(Error::NotSupported);
        }
        Ok((off_g, addr_mask))
    }

    fn from_probe_masks(off_g: u32, addr_mask: usize, napot_mask: usize) -> Result<Self> {
        if napot_mask == 0 {
            return Err(Error::NotSupported);
        }
        let napot_zero_bits = napot_mask.trailing_zeros();
        let napot_low_mask = (1usize << napot_zero_bits) - 1;
        if (napot_mask | napot_low_mask) != addr_mask || napot_zero_bits > off_g {
            return Err(Error::NotSupported);
        }
        // Cores such as T-Head C920 hardwire low `pmpaddr` bits to zero even in
        // NAPOT mode, so the smallest valid NAPOT range needs bit `napot_zero_bits` = 0.
        let g = if napot_zero_bits > 0 {
            off_g.max(napot_zero_bits + 1)
        } else {
            off_g
        };
        let grain_bytes = 1u64.checked_shl(g + 2).ok_or(Error::NotSupported)?;
        Ok(Self {
            grain_bytes,
            addr_mask,
            napot_read_mask: napot_mask,
        })
    }

    fn expected_readback(&self, range: PmpRange, addr: usize) -> Result<usize> {
        match range {
            PmpRange::Napot => {
                let masked_low = self.addr_mask & !self.napot_read_mask;
                if addr & masked_low != masked_low {
                    return Err(Error::InvalidParam);
                }
                Ok(addr & self.napot_read_mask)
            }
            _ => Ok(addr),
        }
    }

    pub(super) fn validate_tor_bound(&self, bound: u64) -> Result<()> {
        if !bound.is_multiple_of(self.grain_bytes) {
            return Err(Error::InvalidParam);
        }
        if bound >> 2 > self.addr_mask as u64 {
            return Err(Error::InvalidAddress);
        }
        Ok(())
    }

    /// A NAPOT range can end at the address limit; a TOR upper bound cannot.
    pub(super) fn slots_needed(&self, region: PmpRegion) -> Result<u8> {
        self.validate_tor_bound(region.start)?;
        if napot_addr(region).is_some() {
            if region.end - region.start < self.grain_bytes {
                return Err(Error::InvalidParam);
            }
            if (region.end - 1) >> 2 > self.addr_mask as u64 {
                return Err(Error::InvalidAddress);
            }
            Ok(1)
        } else {
            self.validate_tor_bound(region.end)?;
            Ok(2)
        }
    }
}

fn napot_addr(region: PmpRegion) -> Option<usize> {
    let size = region.end.checked_sub(region.start)?;
    if size < 8 || !size.is_power_of_two() || !region.start.is_multiple_of(size) {
        return None;
    }
    usize::try_from((region.start >> 2) | ((size >> 3) - 1)).ok()
}

/// Sequential writer confined to the prefix reserved for this startup layout.
pub(super) struct PmpWriter {
    next: u8,
    slots: u8,
    caps: PmpCapabilities,
}

impl PmpWriter {
    /// Probes only the remaining slots needed by the validated layout.
    ///
    /// # Safety
    ///
    /// Continue the same startup operation as [`PmpCapabilities::probe`] on
    /// this hart. Runtime must own the requested prefix and its TOR dependencies.
    pub(super) unsafe fn new(caps: PmpCapabilities, first: u8, slots: u8) -> Result<Self> {
        let slots = first.checked_add(slots).ok_or(Error::Failed)?;
        if slots > MAX_SLOTS {
            return Err(Error::Failed);
        }
        for index in first + 1..slots {
            // SAFETY: Startup already probed the first writable entry.
            unsafe { probe_slot(index)? };
        }
        Ok(Self {
            next: first,
            slots,
            caps,
        })
    }

    /// Sets the OFF lower bound of the first firmware TOR entry.
    ///
    /// # Safety
    ///
    /// Use the layout validated for this writer and retain startup ownership.
    pub(super) unsafe fn set_tor_base(&mut self, start: PhysAddr) -> Result<()> {
        // SAFETY: The caller supplied the validated firmware start.
        unsafe { self.write_slot(PmpRange::Off, PmpPermission::None, start.as_usize() >> 2) }
    }

    /// Extends the firmware TOR sequence up to `end`.
    ///
    /// # Safety
    ///
    /// Supply the next validated bound and retain startup ownership.
    pub(super) unsafe fn push_tor(
        &mut self,
        end: PhysAddr,
        permission: PmpPermission,
    ) -> Result<()> {
        // SAFETY: The preceding bound was verified by the previous write.
        unsafe { self.write_slot(PmpRange::Tor, permission, end.as_usize() >> 2) }
    }

    /// Programs a validated NAPOT region or an OFF+TOR pair.
    ///
    /// # Safety
    ///
    /// Use the layout validated for this writer and retain startup ownership.
    pub(super) unsafe fn push_region(
        &mut self,
        region: PmpRegion,
        permission: PmpPermission,
    ) -> Result<()> {
        // SAFETY: slots_needed checked the same encoding and both bounds.
        unsafe {
            if let Some(addr) = napot_addr(region) {
                self.write_slot(PmpRange::Napot, permission, addr)
            } else {
                // Shift before narrowing: RV32 can also protect a 34-bit alias.
                self.write_slot(
                    PmpRange::Off,
                    PmpPermission::None,
                    (region.start >> 2) as usize,
                )?;
                self.write_slot(PmpRange::Tor, permission, (region.end >> 2) as usize)
            }
        }
    }

    /// Programs the last slot as a catch-all NAPOT region.
    ///
    /// # Safety
    ///
    /// All preceding protections must be installed under startup ownership.
    pub(super) unsafe fn push_full_space(mut self, permission: PmpPermission) -> Result<()> {
        // SAFETY: The mask comes from this hart's probe and all denies precede it.
        unsafe { self.write_slot(PmpRange::Napot, permission, self.caps.addr_mask) }
    }

    /// # Safety
    ///
    /// Retain exclusive startup ownership and supply the next validated entry.
    #[cold]
    unsafe fn write_slot(
        &mut self,
        range: PmpRange,
        permission: PmpPermission,
        addr: usize,
    ) -> Result<()> {
        let index = self.next;
        if index >= self.slots {
            return Err(Error::Failed);
        }
        let entry = PmpEntry {
            range,
            permission,
            locked: false,
        };
        let expected = self.caps.expected_readback(range, addr)?;
        // SAFETY: The probe left this owned slot OFF. MPRV remains clear and
        // no lower-mode access can rely on the intermediate configuration.
        unsafe {
            write_addr(index, addr)?;
            set_cfg(index, entry)?;
            // Read the address in its final mode: OFF/TOR and NAPOT expose
            // different low bits. Each preceding TOR bound was already checked.
            if read_addr(index)? != expected {
                return Err(Error::Failed);
            }
        }
        self.next += 1;
        Ok(())
    }
}

/// Probes the selected slot's NAPOT `pmpaddr` readback mask and leaves the slot OFF on success.
///
/// # Safety
///
/// Same startup invariants as [`probe_slot`]; the slot must already be unlocked and OFF.
unsafe fn probe_napot_slot(index: u8, addr_mask: usize) -> Result<usize> {
    let napot = PmpEntry {
        range: PmpRange::Napot,
        permission: PmpPermission::None,
        locked: false,
    };
    // SAFETY: The unlocked slot does not affect M-mode while MML/MMWP/MPRV are clear.
    unsafe {
        write_addr(index, addr_mask)?;
        let mask = set_cfg(index, napot).and_then(|()| read_addr(index));
        set_cfg(index, PmpEntry::from_bits_truncate(0))?;
        mask
    }
}

/// Leaves an owned slot OFF with its implemented address bits set.
///
/// # Safety
///
/// Startup must own this slot and any following TOR dependency, with base
/// PMP semantics, MPRV clear, IRQs masked and machine trap recovery installed.
/// Do not resume lower modes until the complete layout is installed and fenced.
unsafe fn probe_slot(index: u8) -> Result<usize> {
    // SAFETY: The startup recovery ABI covers absent PMP CSRs. A locked TOR
    // successor also locks this address, even outside the requested prefix.
    unsafe {
        if index + 1 < MAX_SLOTS
            && read_cfg(index + 1).is_ok_and(|next| next.locked && next.range == PmpRange::Tor)
        {
            return Err(Error::NotSupported);
        }
        // set_cfg rejects locked entries before writing. M-mode does not
        // depend on a temporary rule; startup will replace it or stop.
        set_cfg(index, PmpEntry::from_bits_truncate(0))?;
        write_addr(index, PMP_ADDR_MASK)?;
        let mask = read_addr(index)?;
        if mask == 0 {
            return Err(Error::NotSupported);
        }
        Ok(mask)
    }
}

const fn cfg_location(index: u8) -> (u8, usize) {
    let slot = index % size_of::<usize>() as u8;
    // RV32 packs four entries; RV64 packs eight into even-numbered CSRs.
    ((index - slot) / 4, slot as usize * 8)
}

/// # Safety
///
/// Run in M-mode with Runtime trap recovery installed.
unsafe fn read_cfg(index: u8) -> Result<PmpEntry> {
    let (reg, shift) = cfg_location(index);
    // SAFETY: The caller established the machine trap-recovery ABI.
    let word = unsafe { machine::try_read_pmpcfg(reg) }
        .map_err(|_| Error::NotSupported)?
        .ok_or(Error::NotSupported)?;
    Ok(PmpEntry::from_bits_truncate((word >> shift) as u8))
}

/// # Safety
///
/// Own the selected entry if unlocked, in M-mode with trap recovery installed.
/// Preserve all live accesses and synchronize before relying on the update.
unsafe fn set_cfg(index: u8, entry: PmpEntry) -> Result<()> {
    let (reg, shift) = cfg_location(index);
    // SAFETY: Startup excludes concurrent updates; preserve every sibling
    // byte and verify the selected WARL field after the write.
    unsafe {
        let word = machine::try_read_pmpcfg(reg)
            .map_err(|_| Error::NotSupported)?
            .ok_or(Error::NotSupported)?;
        if PmpEntry::from_bits_truncate((word >> shift) as u8).locked {
            return Err(Error::NotSupported);
        }
        let updated = (word & !(0xffusize << shift)) | (usize::from(entry.bits()) << shift);
        if !machine::try_write_pmpcfg(reg, updated).map_err(|_| Error::NotSupported)?
            || read_cfg(index)? != entry
        {
            return Err(Error::Failed);
        }
    }
    Ok(())
}

/// # Safety
///
/// Run in M-mode with Runtime trap recovery installed.
unsafe fn read_addr(index: u8) -> Result<usize> {
    // SAFETY: The caller established the machine trap-recovery ABI.
    unsafe { machine::try_read_pmpaddr(index) }
        .map_err(|_| Error::NotSupported)?
        .ok_or(Error::NotSupported)
}

/// # Safety
///
/// Own the unlocked address and any following TOR dependency in M-mode
/// with trap recovery installed. Keep live accesses valid until synchronization.
unsafe fn write_addr(index: u8, value: usize) -> Result<()> {
    // SAFETY: The caller owns the address and any affected TOR boundary.
    if !unsafe { machine::try_write_pmpaddr(index, value) }.map_err(|_| Error::NotSupported)? {
        return Err(Error::NotSupported);
    }
    Ok(())
}
