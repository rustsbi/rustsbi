//! Startup-only PMP capability discovery and layout installation.
//!
//! See the [RISC-V PMP specification](https://docs.riscv.org/reference/isa/v20260120/priv/machine.html#pmp).

use core::mem::{ManuallyDrop, size_of};

use csr::{
    Read,
    standard::isa::privileged::machine::{self, PmpEntry, PmpPermission, PmpRange},
};

use super::PmpRegion;
use crate::{
    Error, Result,
    hart::{hart_local, local},
    memory::{PhysAddr, PhysAddrRange},
    sync::Once,
};

/// Exclusive architectural physical address limit (RV32: 34 bits, RV64: 56 bits).
pub(super) const MAX_PMP_ADDR: u64 = if usize::BITS == 32 { 1 << 34 } else { 1 << 56 };
const PMP_ADDR_MASK: usize = ((MAX_PMP_ADDR - 1) >> 2) as usize;
const MAX_SLOTS: u8 = 64;

hart_local! {
    static PMP_CAPABILITIES: ManuallyDrop<Once<PmpCapabilities>> = ManuallyDrop::new(Once::new());
}

/// Limits derived from this hart's OFF and NAPOT `pmpaddr0` readbacks.
pub(crate) struct PmpCapabilities {
    grain_bytes: u64,
    addr_mask: usize,
    napot_read_mask: usize,
}

impl PmpCapabilities {
    pub(crate) fn current() -> Result<&'static Self> {
        if !local::is_ready() {
            return Err(Error::InvalidState);
        }
        PMP_CAPABILITIES.current().get().ok_or(Error::InvalidState)
    }

    pub(crate) fn granularity(&self) -> u64 {
        self.grain_bytes
    }

    pub(crate) fn validate_range(&self, range: PhysAddrRange) -> Result<()> {
        self.slots_needed(PmpRegion::from_range(range)).map(|_| ())
    }

    /// Caches this hart's grain, address width and NAPOT readback mask.
    /// Recheck the security configuration on every installation, including reset re-entry.
    ///
    /// # Safety
    ///
    /// The current hart's local storage must be ready. Uphold the startup
    /// contract of [`super::PmpLayout::apply_current_hart`] and synchronize
    /// translations after probing, including on failure.
    pub(crate) unsafe fn init_current() -> Result<&'static Self> {
        // SAFETY: Startup installed machine trap recovery. An absent mseccfg
        // traps; MML and MMWP would invalidate our base-PMP access assumptions.
        if unsafe { machine::Mseccfg::try_read() }
            .is_ok_and(|cfg| cfg.get(machine::Mseccfg::MML) || cfg.get(machine::Mseccfg::MMWP))
        {
            return Err(Error::NotSupported);
        }

        PMP_CAPABILITIES.current().try_call_once(|| {
            // SAFETY: Firmware owns slot zero and the following TOR bound.
            // MML/MMWP/MPRV are clear, so a temporary unlocked NAPOT entry
            // does not restrict M-mode accesses. Restore it after both probes.
            unsafe {
                probe_slot(0, |off_mask| {
                    let (off_g, addr_mask) = Self::addr_mask_from_off(off_mask)?;
                    let napot_mask = probe_napot_slot0(addr_mask)?;
                    Self::from_probe_masks(off_g, addr_mask, napot_mask)
                })
            }
        })
    }

    fn addr_mask_from_off(off_mask: usize) -> Result<(u32, usize)> {
        if off_mask == 0 {
            return Err(Error::NotSupported);
        }
        // OFF masks the low G bits. NAPOT can use the entire implemented width.
        let off_g = off_mask.trailing_zeros();
        let addr_mask = off_mask | ((1usize << off_g) - 1);
        if addr_mask & addr_mask.wrapping_add(1) != 0 || addr_mask as u64 >= MAX_PMP_ADDR >> 2 {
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
    caps: &'static PmpCapabilities,
}

impl PmpWriter {
    /// Prepares only the slots needed by the validated layout.
    ///
    /// # Safety
    ///
    /// Use the current hart's capabilities. Runtime must own the requested
    /// prefix and its TOR dependencies.
    pub(super) unsafe fn new(caps: &'static PmpCapabilities, slots: u8) -> Result<Self> {
        if slots > MAX_SLOTS {
            return Err(Error::Failed);
        }
        for index in 1..slots {
            // SAFETY: Startup owns this prefix and its TOR dependencies.
            unsafe { probe_slot(index, |_| Ok(()))? };
        }
        // SAFETY: Slot one is now OFF. The capability probe restored slot zero.
        unsafe { set_cfg(0, PmpEntry::from_bits_truncate(0))? };
        Ok(Self {
            next: 0,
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
        // SAFETY: The writer left this owned slot OFF. MPRV remains clear and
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

/// Probes slot 0's NAPOT `pmpaddr` readback mask and leaves the slot OFF on success.
///
/// # Safety
///
/// Same startup invariants as [`probe_slot`]; slot 0 must already be unlocked and OFF.
unsafe fn probe_napot_slot0(addr_mask: usize) -> Result<usize> {
    let napot = PmpEntry {
        range: PmpRange::Napot,
        permission: PmpPermission::None,
        locked: false,
    };
    // SAFETY: Unlocked slot 0 does not affect M-mode while MML/MMWP/MPRV are clear.
    unsafe {
        write_addr(0, addr_mask)?;
        let mask = set_cfg(0, napot).and_then(|()| read_addr(0));
        set_cfg(0, PmpEntry::from_bits_truncate(0))?;
        mask
    }
}

/// Passes the OFF mask to `probe` while the slot is still unlocked and OFF.
/// Restore entry zero before board policy runs, even if probing fails.
/// Installation takes over the remaining slots.
///
/// # Safety
///
/// Startup must own this slot and any following TOR dependency, with base
/// PMP semantics, MPRV clear, IRQs masked and machine trap recovery installed.
/// Do not resume lower modes until the complete layout is installed and fenced.
unsafe fn probe_slot<T>(index: u8, probe: impl FnOnce(usize) -> Result<T>) -> Result<T> {
    // SAFETY: The startup recovery ABI covers absent PMP CSRs. A locked TOR
    // successor also locks this address, even outside the requested prefix.
    unsafe {
        if index + 1 < MAX_SLOTS
            && read_cfg(index + 1).is_ok_and(|next| next.locked && next.range == PmpRange::Tor)
        {
            return Err(Error::NotSupported);
        }
        let saved = if index == 0 {
            Some((read_cfg(index)?, read_addr(index)?))
        } else {
            None
        };
        set_cfg(index, PmpEntry::from_bits_truncate(0))?;
        let result = write_addr(index, PMP_ADDR_MASK)
            .and_then(|()| read_addr(index))
            .and_then(|mask| {
                if mask == 0 {
                    return Err(Error::NotSupported);
                }
                probe(mask)
            });
        if let Some((entry, addr)) = saved {
            write_addr(index, addr)?;
            set_cfg(index, entry)?;
            if read_addr(index)? != addr {
                return Err(Error::Failed);
            }
        }
        result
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
