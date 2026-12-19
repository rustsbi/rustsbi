//! Startup-only PMP probing and programming. Probed entries are overwritten, not restored.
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
const MAX_ENTRIES: u8 = 64;

/// Sequential writer for the current hart's leading PMP entries.
pub(super) struct PmpWriter {
    /// Effective PMP grain in bytes.
    grain: u64,
    addr_mask: usize,
    napot_read_mask: usize,
    next: u8,
}

impl PmpWriter {
    /// Probes the address encoding and leaves entry zero ready for the first write.
    ///
    /// # Safety
    ///
    /// Uphold [`super::PmpLayout::apply_current_hart`]'s startup contract on this
    /// hart through the final translation synchronization. Stop on the first error.
    pub(super) unsafe fn probe() -> Result<Self> {
        // SAFETY: Startup installed machine trap recovery. An absent mseccfg
        // traps; MML and MMWP would invalidate our base-PMP access assumptions.
        if unsafe { machine::Mseccfg::try_read() }
            .is_ok_and(|cfg| cfg.get(machine::Mseccfg::MML) || cfg.get(machine::Mseccfg::MMWP))
        {
            return Err(Error::NotSupported);
        }

        // SAFETY: Startup owns entry zero and the following TOR boundary.
        let off_mask = unsafe { prepare_entry(0)? };
        // OFF hides the low G bits of the implemented address field.
        let mut g = off_mask.trailing_zeros();
        let addr_mask = off_mask | ((1usize << g) - 1);
        if addr_mask & addr_mask.wrapping_add(1) != 0 || addr_mask as u64 >= MAX_PMP_ADDR >> 2 {
            return Err(Error::NotSupported);
        }

        let napot = PmpEntry {
            range: PmpRange::Napot,
            permission: PmpPermission::None,
            locked: false,
        };
        // SAFETY: Entry zero is OFF and unlocked. Startup keeps live accesses
        // valid while probing with MML, MMWP and MPRV clear.
        let napot_read_mask = unsafe {
            write_addr(0, addr_mask)?;
            let mask = set_cfg(0, napot).and_then(|()| read_addr(0));
            set_cfg(0, PmpEntry::from_bits_truncate(0))?;
            mask?
        };

        // Normally all implemented bits read back as ones. Some harts hardwire
        // low bits to zero even in NAPOT, hiding part of the size encoding.
        if napot_read_mask != addr_mask {
            let zeros = napot_read_mask.trailing_zeros();
            if zeros > g || (napot_read_mask | ((1usize << zeros) - 1)) != addr_mask {
                return Err(Error::NotSupported);
            }
            // The smallest NAPOT encoding needs G-1 trailing ones.
            if zeros == g {
                g += 1;
            }
        }
        Ok(Self {
            grain: 1u64 << (g + 2),
            addr_mask,
            napot_read_mask,
            next: 0,
        })
    }

    fn encode_bound(&self, bound: u64) -> Result<usize> {
        if !bound.is_multiple_of(self.grain) {
            return Err(Error::InvalidParam);
        }
        // Shift before narrowing: RV32 can also protect a 34-bit alias.
        let addr = bound >> 2;
        if addr > self.addr_mask as u64 {
            return Err(Error::InvalidAddress);
        }
        Ok(addr as usize)
    }

    /// Sets the OFF lower bound of the first firmware TOR entry.
    ///
    /// # Safety
    ///
    /// Call first under [`Self::probe`]'s startup contract.
    pub(super) unsafe fn set_tor_base(&mut self, start: PhysAddr) -> Result<()> {
        let addr = self.encode_bound(start.as_u64())?;
        // SAFETY: The probe prepared entry zero for this lower bound.
        unsafe { self.write_entry(PmpRange::Off, PmpPermission::None, addr) }
    }

    /// Extends the firmware TOR sequence up to `end`.
    ///
    /// # Safety
    ///
    /// Continue [`Self::probe`]'s startup operation after writing the lower bound.
    pub(super) unsafe fn write_tor(
        &mut self,
        end: PhysAddr,
        permission: PmpPermission,
    ) -> Result<()> {
        let addr = self.encode_bound(end.as_u64())?;
        // SAFETY: The preceding entry holds the verified lower bound.
        unsafe { self.write_entry(PmpRange::Tor, permission, addr) }
    }

    /// Writes a naturally aligned power-of-two region or an OFF+TOR pair.
    ///
    /// # Safety
    ///
    /// Continue [`Self::probe`]'s startup operation with the next layout region.
    pub(super) unsafe fn write_region(
        &mut self,
        region: PmpRegion,
        permission: PmpPermission,
    ) -> Result<()> {
        let start = self.encode_bound(region.start)?;
        let size = region.end - region.start;
        if size >= 8 && size.is_power_of_two() && region.start.is_multiple_of(size) {
            if size < self.grain {
                return Err(Error::InvalidParam);
            }
            // NAPOT can end at the exclusive address limit, unlike TOR.
            if (region.end - 1) >> 2 > self.addr_mask as u64 {
                return Err(Error::InvalidAddress);
            }
            let addr = start | ((size >> 3) - 1) as usize;
            // SAFETY: This region occupies the next owned entry.
            unsafe { self.write_entry(PmpRange::Napot, permission, addr) }
        } else {
            let end = self.encode_bound(region.end)?;
            // SAFETY: Startup owns both entries. Verify the lower bound before
            // enabling TOR; an error stops the sequence without a catch-all.
            unsafe {
                self.write_entry(PmpRange::Off, PmpPermission::None, start)?;
                self.write_entry(PmpRange::Tor, permission, end)
            }
        }
    }

    /// Ends the layout with a catch-all NAPOT entry.
    ///
    /// # Safety
    ///
    /// Install all higher-priority protections first under [`Self::probe`]'s contract.
    pub(super) unsafe fn write_full_space(mut self, permission: PmpPermission) -> Result<()> {
        // SAFETY: All preceding protections are installed and verified.
        unsafe { self.write_entry(PmpRange::Napot, permission, self.addr_mask) }
    }

    /// # Safety
    ///
    /// Write the next entry of the owned layout under [`Self::probe`]'s contract.
    unsafe fn write_entry(
        &mut self,
        range: PmpRange,
        permission: PmpPermission,
        addr: usize,
    ) -> Result<()> {
        let index = self.next;
        if index >= MAX_ENTRIES {
            return Err(Error::Failed);
        }
        let expected = if range == PmpRange::Napot {
            let masked_low = self.addr_mask & !self.napot_read_mask;
            if addr & masked_low != masked_low {
                return Err(Error::InvalidParam);
            }
            addr & self.napot_read_mask
        } else {
            addr
        };
        let cfg = PmpEntry {
            range,
            permission,
            locked: false,
        };
        // SAFETY: Startup owns this entry and any dependent TOR boundary.
        // The probe already left entry zero OFF and unlocked.
        unsafe {
            if index != 0 {
                prepare_entry(index)?;
            }
            write_addr(index, addr)?;
            set_cfg(index, cfg)?;
            // Low address bits must be checked in the final matching mode.
            if read_addr(index)? != expected {
                return Err(Error::Failed);
            }
        }
        self.next += 1;
        Ok(())
    }
}

/// Leaves an owned entry OFF and returns its nonzero address readback mask.
///
/// # Safety
///
/// Startup must own this entry and any following TOR dependency, with base
/// PMP semantics, MPRV clear, IRQs masked and machine trap recovery installed.
/// Keep live accesses valid across intermediate settings, including changes
/// to the next TOR lower bound. Enter lower modes only after installation and synchronization.
unsafe fn prepare_entry(index: u8) -> Result<usize> {
    // SAFETY: The startup recovery ABI covers absent PMP CSRs. A locked TOR
    // successor also locks this address, even outside the requested prefix.
    unsafe {
        if index < MAX_ENTRIES - 1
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
    let byte = index % size_of::<usize>() as u8;
    // RV32 packs four entries; RV64 packs eight into even-numbered CSRs.
    ((index - byte) / 4, byte as usize * 8)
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
