//! Low-level RISC-V supervisor/hypervisor translation fences and VMID probing.

use csr::{
    Read, Write,
    standard::isa::{
        privileged::{
            hypervisor::{GuestAddressSpace, GuestPagingMode, Hgatp},
            machine::{Misa, Mstatus},
            virtual_supervisor::Vsatp,
        },
        values::address::AddressSpace,
    },
};

use super::FlushRange;
use crate::{
    Error, Result,
    hart::{HartIsa, Xlen, hart_local},
    instruction::{self, arch},
    irq::{self, DisabledLocalIrqGuard},
    sync::Once,
};

#[derive(Clone, Copy)]
struct VmidCaps {
    paging_mode: Option<GuestPagingMode>,
    vmid_mask: usize,
}

use core::mem::ManuallyDrop;

hart_local! {
    static VMID_CAPS: ManuallyDrop<Once<VmidCaps>> = ManuallyDrop::new(Once::new());
}

/// Probes G-stage paging mode and implemented VMID width once during hart startup.
///
/// # Safety
///
/// Call in M-mode during startup with `MPRV` clear and local interrupts masked.
pub(crate) unsafe fn init_current_hypervisor(_irq: &DisabledLocalIrqGuard) {
    let isa = HartIsa::read_current();
    let Some(hsxlen) = isa.supervisor_xlen().filter(|_| isa.has_hypervisor()) else {
        return;
    };
    VMID_CAPS.current().call_once(|| {
        // SAFETY: Startup owns `hgatp` and `vsatp` with local IRQs masked and `MPRV` clear.
        unsafe { probe_vmid_caps(hsxlen) }
    });
}

/// Returns the VMID of the current hart's active guest address space.
pub fn current_guest_vmid() -> Result<usize> {
    let hsxlen = read_hs_xlen()?;
    Hgatp::read().vmid_for(hsxlen).ok_or(Error::NotSupported)
}

/// Flushes supervisor virtual-address translations using `SFENCE.VMA`.
pub(super) fn sfence_vma(range: FlushRange, asid: Option<usize>) {
    let mut pages = range.iter_pages();
    let first = match &mut pages {
        None => None,
        Some(iter) => match iter.next() {
            Some(page) => Some(page),
            None => return,
        },
    };
    let irq = irq::disable_local();
    if !instruction::try_sfence_vma(first, asid, &irq) {
        return;
    }
    drop(irq);
    if let Some(pages) = pages {
        for page in pages {
            // SAFETY: The first `sfence.vma` succeeded, proving hardware support.
            unsafe {
                match asid {
                    None => arch::sfence_vma_vaddr(page),
                    Some(asid) => arch::sfence_vma(page, asid),
                }
            }
        }
    }
}

/// Flushes guest physical-address translations using `HFENCE.GVMA`.
pub(super) fn hfence_gvma(range: FlushRange, vmid: Option<usize>) -> Result<()> {
    if !Misa::read().has_extension('H') {
        return Err(Error::NotSupported);
    }
    match range.iter_pages() {
        Some(pages) => {
            for page in pages {
                issue_hfence_gvma(Some(page), vmid);
            }
        }
        None => issue_hfence_gvma(None, vmid),
    }
    Ok(())
}

/// Flushes guest virtual-address translations for `vmid` using `HFENCE.VVMA`.
pub(super) fn hfence_vvma(range: FlushRange, asid: Option<usize>, vmid: usize) -> Result<()> {
    let hsxlen = read_hs_xlen()?;
    let _irq = irq::disable_local();
    if Mstatus::read().get(Mstatus::MPRV) {
        return Err(Error::InvalidState);
    }
    if vmid > GuestAddressSpace::max_vmid_for(hsxlen) {
        return Err(Error::NotSupported);
    }
    let saved_hgatp = Hgatp::read();
    let saved_mode = saved_hgatp.mode_for(hsxlen).ok_or(Error::NotSupported)?;
    if saved_hgatp.vmid_for(hsxlen) == Some(vmid) {
        flush_vvma_range(range, asid);
        return Ok(());
    }
    let caps = VMID_CAPS
        .current()
        .get()
        .copied()
        .unwrap_or_else(|| unsafe { probe_vmid_caps(hsxlen) });
    let Some(mode) = caps.paging_mode else {
        // Bare-only hypervisor: every VMID aliases the sole VMID-0 context.
        flush_vvma_range(range, asid);
        return Ok(());
    };
    let effective_vmid = vmid & caps.vmid_mask;
    let base = if saved_mode != 0 {
        saved_hgatp
    } else {
        GuestAddressSpace::paged(mode, 0).expect("probed mode matches HSXLEN")
    };
    let target_hgatp = base
        .with_vmid(effective_vmid, hsxlen)
        .expect("validated paged VMID");

    let saved_vsatp = Vsatp::read();
    // SAFETY: H is present, local IRQs are masked, and `MPRV` is clear. Clearing
    // `vsatp` to Bare prevents speculative guest walks while switching `hgatp`.
    unsafe {
        Vsatp::write(AddressSpace::bare());
        Hgatp::write(target_hgatp);
        arch::hfence_gvma_all();
    }
    flush_vvma_range(range, asid);
    // SAFETY: Restore original `hgatp` and synchronize before restoring `vsatp`.
    unsafe {
        Hgatp::write(saved_hgatp);
        arch::hfence_gvma_all();
        Vsatp::write(saved_vsatp);
    }
    Ok(())
}

fn read_hs_xlen() -> Result<Xlen> {
    let isa = HartIsa::read_current();
    if !isa.has_hypervisor() {
        return Err(Error::NotSupported);
    }
    isa.supervisor_xlen().ok_or(Error::NotSupported)
}

#[inline]
fn issue_hfence_gvma(address: Option<usize>, vmid: Option<usize>) {
    // HFENCE.GVMA encodes a guest physical address in units of four bytes.
    let gaddr = address.map(|addr| addr >> 2);
    // SAFETY: Caller verified H extension support on the current hart.
    unsafe {
        match (gaddr, vmid) {
            (None, None) => arch::hfence_gvma_all(),
            (None, Some(vmid)) => arch::hfence_gvma_vmid(vmid),
            (Some(gaddr), None) => arch::hfence_gvma_gaddr(gaddr),
            (Some(gaddr), Some(vmid)) => arch::hfence_gvma(gaddr, vmid),
        }
    }
}

#[inline]
fn issue_hfence_vvma(address: Option<usize>, asid: Option<usize>) {
    // SAFETY: Caller verified H extension support and selected the target guest context.
    unsafe {
        match (address, asid) {
            (None, None) => arch::hfence_vvma_all(),
            (None, Some(asid)) => arch::hfence_vvma_asid(asid),
            (Some(addr), None) => arch::hfence_vvma_vaddr(addr),
            (Some(addr), Some(asid)) => arch::hfence_vvma(addr, asid),
        }
    }
}

fn flush_vvma_range(range: FlushRange, asid: Option<usize>) {
    match range.iter_pages() {
        Some(pages) => {
            for page in pages {
                issue_hfence_vvma(Some(page), asid);
            }
        }
        None => issue_hfence_vvma(None, asid),
    }
}

unsafe fn probe_vmid_caps(hsxlen: Xlen) -> VmidCaps {
    let modes: &[GuestPagingMode] = match hsxlen {
        Xlen::X32 => &[GuestPagingMode::Sv32x4],
        Xlen::X64 => &[
            GuestPagingMode::Sv39x4,
            GuestPagingMode::Sv48x4,
            GuestPagingMode::Sv57x4,
        ],
    };
    let saved_hgatp = Hgatp::read();
    let saved_vsatp = Vsatp::read();
    unsafe { Vsatp::write(AddressSpace::bare()) };

    let mut caps = VmidCaps {
        paging_mode: None,
        vmid_mask: 0,
    };
    let max_vmid = GuestAddressSpace::max_vmid_for(hsxlen);
    for &mode in modes {
        let probe = GuestAddressSpace::paged(mode, 0)
            .expect("mode matches HSXLEN")
            .with_vmid(max_vmid, hsxlen)
            .expect("max VMID fits HSXLEN");
        unsafe {
            Hgatp::write(probe);
            arch::hfence_gvma_all();
        }
        let readback = Hgatp::read();
        if readback.mode_for(hsxlen) == Some(mode as u8)
            && let Some(mask) = readback.vmid_for(hsxlen)
            && (mask & mask.wrapping_add(1)) == 0
        {
            caps = VmidCaps {
                paging_mode: Some(mode),
                vmid_mask: mask,
            };
            break;
        }
    }
    unsafe {
        Hgatp::write(saved_hgatp);
        arch::hfence_gvma_all();
        Vsatp::write(saved_vsatp);
    }
    caps
}
