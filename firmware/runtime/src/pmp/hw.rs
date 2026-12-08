//! RISC-V PMP register probing, NAPOT/TOR encoding, and sequential programming.
//!
//! Follows the [RISC-V PMP specification](https://docs.riscv.org/reference/isa/v20260120/priv/machine.html#pmp).

use csr::standard::isa::privileged::machine::{self, PmpEntry, PmpPermission, PmpRange};

use super::PmpRegion;
use crate::{instruction, irq::DisabledLocalIrqGuard, memory::PhysAddr};

/// Exclusive upper bound of physical addresses representable in `pmpaddr` (34-bit on RV32, 56-bit on RV64).
pub(super) const MAX_PMP_ADDR: u64 = if usize::BITS == 32 {
    1u64 << 34
} else {
    1u64 << 56
};

/// Returns how many PMP entries `region` requires (1 for NAPOT, 2 for TOR).
pub(super) fn slots_needed(region: PmpRegion) -> usize {
    if encode_napot(region).is_some() { 1 } else { 2 }
}

/// Encodes `region` as a single `pmpaddr` NAPOT word when aligned and power-of-two sized.
pub(super) fn encode_napot(region: PmpRegion) -> Option<usize> {
    let size = region.end.checked_sub(region.start)?;
    if size < 8 || !size.is_power_of_two() || (region.start & (size - 1)) != 0 {
        return None;
    }
    if region.end > MAX_PMP_ADDR {
        return None;
    }
    usize::try_from((region.start >> 2) | ((size >> 3) - 1)).ok()
}

/// Probes how many leading PMP entries starting at slot 0 are implemented and writable.
///
/// # Safety
///
/// Run in M-mode with `MPRV` clear and local interrupts masked.
pub(super) unsafe fn writable_slot_count(_irq: &DisabledLocalIrqGuard) -> usize {
    let mut count = 0usize;
    for index in 0..64u8 {
        // SAFETY: Caller guarantees M-mode ownership with local IRQs masked.
        if !unsafe { is_slot_writable(index) } {
            break;
        }
        count += 1;
    }
    count
}

unsafe fn is_slot_writable(index: u8) -> bool {
    let Some(entry) = (unsafe { try_read_cfg_entry(index) }) else {
        return false;
    };
    let Ok(Some(original)) = (unsafe { machine::try_read_pmpaddr(index) }) else {
        return false;
    };
    if entry.locked {
        return false;
    }
    // Per RISC-V Privileged Spec §3.7.1, a TOR entry at `index + 1` locks
    // `pmpaddr[index]` when locked, or proves `index` is implemented when unlocked.
    if index + 1 < 64
        && let Some(next) = unsafe { try_read_cfg_entry(index + 1) }
        && next.range == PmpRange::Tor
    {
        return !next.locked;
    }
    if entry.range != PmpRange::Off || original != 0 {
        return true;
    }
    // Unimplemented PMP entries are hardwired to zero.
    let Ok(true) = (unsafe { machine::try_write_pmpaddr(index, usize::MAX) }) else {
        return false;
    };
    let readback = unsafe { machine::try_read_pmpaddr(index) }
        .ok()
        .flatten()
        .unwrap_or(0);
    let _ = unsafe { machine::try_write_pmpaddr(index, 0) };
    readback != 0
}

/// Sequential writer for leading PMP slots starting at index 0.
pub(super) struct PmpWriter {
    next: u8,
    prev_addr: usize,
}

impl PmpWriter {
    pub(super) const fn new() -> Self {
        Self {
            next: 0,
            prev_addr: 0,
        }
    }

    /// Writes an OFF lower-bound entry for a subsequent TOR entry.
    pub(super) unsafe fn set_tor_base(&mut self, addr: PhysAddr) {
        let encoded = addr.as_usize() >> 2;
        // SAFETY: Caller verified PMP slot capacity and M-mode ownership.
        unsafe { self.write_slot(PmpRange::Off, PmpPermission::None, encoded) };
    }

    /// Writes a TOR entry ending at `end` with `permission`.
    pub(super) unsafe fn push_tor(&mut self, end: PhysAddr, permission: PmpPermission) {
        let encoded = end.as_usize() >> 2;
        let lower = self.prev_addr;
        // SAFETY: Caller verified PMP slot capacity and M-mode ownership.
        let index = unsafe { self.write_slot(PmpRange::Tor, permission, encoded) };
        if permission == PmpPermission::None {
            verify_tor_entry(index, lower, encoded, permission);
        }
    }

    /// Writes `region` using a single NAPOT entry when possible, or an OFF+TOR pair.
    pub(super) unsafe fn push_region(&mut self, region: PmpRegion, permission: PmpPermission) {
        if let Some(encoded) = encode_napot(region) {
            // SAFETY: Caller verified PMP slot capacity and M-mode ownership.
            let index = unsafe { self.write_slot(PmpRange::Napot, permission, encoded) };
            if permission == PmpPermission::None {
                verify_napot_entry(index, encoded, permission);
            }
        } else {
            let start = (region.start >> 2) as usize;
            let end = (region.end >> 2) as usize;
            // SAFETY: Caller verified PMP slot capacity and M-mode ownership.
            unsafe {
                self.write_slot(PmpRange::Off, PmpPermission::None, start);
                let index = self.write_slot(PmpRange::Tor, permission, end);
                if permission == PmpPermission::None {
                    verify_tor_entry(index, start, end, permission);
                }
            }
        }
    }

    /// Writes a catch-all NAPOT entry spanning the entire physical address space.
    pub(super) unsafe fn push_full_space(&mut self, permission: PmpPermission) {
        // SAFETY: Caller verified PMP slot capacity and M-mode ownership.
        unsafe { self.write_slot(PmpRange::Napot, permission, usize::MAX) };
    }

    /// Synchronizes address translations after completing PMP writes.
    pub(super) fn finish(self, irq: &DisabledLocalIrqGuard) {
        instruction::synchronize_translations(irq);
    }

    unsafe fn write_slot(
        &mut self,
        range: PmpRange,
        permission: PmpPermission,
        encoded_addr: usize,
    ) -> u8 {
        let index = self.next;
        let entry = PmpEntry {
            range,
            permission,
            locked: false,
        };
        assert!(
            // SAFETY: Caller owns leading PMP CSRs and keeps live firmware accesses valid.
            unsafe { write_entry(index, entry, encoded_addr) },
            "invalid PMP entry index {index}"
        );
        self.prev_addr = encoded_addr;
        self.next += 1;
        index
    }
}

fn verify_tor_entry(index: u8, lower: usize, upper: usize, permission: PmpPermission) {
    let expected = PmpEntry {
        range: PmpRange::Tor,
        permission,
        locked: false,
    };
    assert_eq!(machine::read_pmpaddr(index - 1), Some(lower));
    assert_eq!(read_entry(index), Some((expected, upper)));
}

fn verify_napot_entry(index: u8, encoded: usize, permission: PmpPermission) {
    let expected = PmpEntry {
        range: PmpRange::Napot,
        permission,
        locked: false,
    };
    let (actual_entry, actual_addr) =
        read_entry(index).expect("written PMP entry must be readable");
    assert_eq!(actual_entry, expected);
    assert!(
        napot_readback_matches(encoded, actual_addr),
        "PMP[{index}] NAPOT readback mismatch: written {encoded:#x}, read {actual_addr:#x}"
    );
}

fn napot_readback_matches(written: usize, read_back: usize) -> bool {
    if read_back == written {
        return true;
    }
    // Implementations with PMP granularity G >= 2 (e.g. T-Head C920, 4 KiB)
    // may hardwire unimplemented low `pmpaddr[G-2:0]` bits to zero on readback.
    let trailing_ones = written.trailing_ones();
    let napot_mask = if trailing_ones >= usize::BITS {
        usize::MAX
    } else {
        (1usize << trailing_ones) - 1
    };
    let cleared = written & !read_back;
    let extra = read_back & !written;
    extra == 0
        && (cleared & !napot_mask) == 0
        && cleared.checked_add(1).is_some_and(usize::is_power_of_two)
}

const fn cfg_location(index: u8) -> (u8, usize) {
    let slot = index % size_of::<usize>() as u8;
    // The first entry of pmpcfgN is 4*N. An RV64 word spans eight entries.
    let cfg_reg = (index - slot) / 4;
    (cfg_reg, slot as usize)
}

unsafe fn try_read_cfg_entry(index: u8) -> Option<PmpEntry> {
    let (cfg_reg, slot) = cfg_location(index);
    let cfg_word = unsafe { machine::try_read_pmpcfg(cfg_reg) }.ok()??;
    Some(PmpEntry::from_bits_truncate((cfg_word >> (slot * 8)) as u8))
}

unsafe fn write_entry(index: u8, entry: PmpEntry, addr: usize) -> bool {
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

fn read_entry(index: u8) -> Option<(PmpEntry, usize)> {
    let (cfg_reg, slot) = cfg_location(index);
    let word = machine::read_pmpcfg(cfg_reg)?;
    let addr = machine::read_pmpaddr(index)?;
    let entry = PmpEntry::from_bits_truncate((word >> (slot * 8)) as u8);
    Some((entry, addr))
}
