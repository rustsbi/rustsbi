//! Current-hart fence execution.

use csr::{
    Read, Write,
    standard::isa::{
        privileged::{
            hypervisor::{GuestAddressSpace, GuestPagingMode, Hgatp},
            machine::Mstatus,
            virtual_supervisor::Vsatp,
        },
        values::address::AddressSpace,
    },
};

use super::{LocalFence, Xlen, is_valid_asid_for, translation, vmid_bits_from_readback};
use crate::{Error, Result, hart, instruction, irq};

/// Returns the VMID of the current hart's active guest address space.
///
/// Call from M-mode. Returns [`Error::NotSupported`] if H, the register layout,
/// or a VMID matching the observed capacity cannot be established.
pub fn current_guest_vmid() -> Result<usize> {
    irq::with_local_disabled(|_| {
        require_hypervisor()?;
        let hsxlen = hart::supervisor_xlen().ok_or(Error::NotSupported)?;
        let vmid = guest_vmid(Hgatp::read(), hsxlen)?;
        validate_local_vmid(vmid, hsxlen).map_err(|_| Error::NotSupported)?;
        Ok(vmid)
    })
}

/// Executes the requested fence on the current hart.
///
/// Run in M-mode with `MPRV` clear.
/// Supply ASIDs and VMIDs within the target context's architectural width.
/// A Bare-only hart may reject `SFENCE.VMA`. Recovery completes the request
/// and overwrites live machine trap metadata.
/// A VMID-scoped fence requires the requested VMID to fit the width observed
/// on this hart. A temporary guest VMID switch verifies both guest CSRs before
/// releasing local IRQ exclusion. A restore mismatch does not return.
///
/// Returns [`Error::InvalidArgs`] for a nonempty page range with zero stride
/// or an out-of-range guest ASID or VMID,
/// [`Error::NotReady`] for a nonempty supervisor fence before trap recovery is
/// ready or for a guest virtual fence with `MPRV` set, and [`Error::NotSupported`]
/// when H is unavailable or the requested guest context cannot be selected.
pub fn execute_local(fence: LocalFence) -> Result<()> {
    match fence {
        LocalFence::Instruction => instruction::fence_i(),
        LocalFence::Supervisor { range, asid } => fence_supervisor(range.pages()?, asid)?,
        LocalFence::GuestPhysical { range, vmid } => {
            let addresses = range.pages()?;
            require_hypervisor()?;
            irq::with_local_disabled(|_| -> Result<()> {
                if let Some(vmid) = vmid {
                    let hsxlen = hart::supervisor_xlen().ok_or(Error::NotSupported)?;
                    validate_local_vmid(vmid, hsxlen)?;
                }
                for_each_address(addresses, |address| translation::hfence_gvma(address, vmid));
                Ok(())
            })?;
        }
        LocalFence::GuestVirtual { range, asid, vmid } => {
            let addresses = range.pages()?;
            require_hypervisor()?;
            irq::with_local_disabled(|irq| {
                let hsxlen = hart::supervisor_xlen().ok_or(Error::NotSupported)?;
                validate_local_vmid(vmid, hsxlen)?;
                if asid.is_some_and(|asid| !is_valid_asid_for(asid, hsxlen)) {
                    return Err(Error::InvalidArgs);
                }
                if Mstatus::read().get(Mstatus::MPRV) {
                    return Err(Error::NotReady);
                }
                // SAFETY: H is available and MPRV is clear under local IRQ exclusion.
                unsafe {
                    with_guest_vmid(irq, vmid, hsxlen, || {
                        for_each_address(addresses, |address| {
                            translation::hfence_vvma(address, asid);
                        });
                    })
                }
            })?;
        }
    }
    Ok(())
}

fn fence_supervisor(
    mut pages: Option<impl Iterator<Item = usize>>,
    asid: Option<usize>,
) -> Result<()> {
    let first = match &mut pages {
        None => None,
        Some(pages) => match pages.next() {
            Some(page) => Some(page),
            None => return Ok(()),
        },
    };
    let supported = irq::with_local_disabled(|_| {
        if !crate::recovery::is_ready() {
            return Err(Error::NotReady);
        }
        // SAFETY: The Runtime trap entry, MPRV and mscratch were checked with IRQs masked.
        Ok(unsafe { translation::try_sfence_vma(first, asid) })
    })?;
    if supported && let Some(pages) = pages {
        for page in pages {
            translation::sfence_vma_page(page, asid);
        }
    }
    Ok(())
}

fn for_each_address(
    addresses: Option<impl Iterator<Item = usize>>,
    mut for_each_fn: impl FnMut(Option<usize>),
) {
    match addresses {
        Some(addresses) => addresses.map(Some).for_each(for_each_fn),
        None => for_each_fn(None),
    }
}

fn require_hypervisor() -> Result<()> {
    if hart::has_hypervisor() {
        Ok(())
    } else {
        Err(Error::NotSupported)
    }
}

fn validate_local_vmid(vmid: usize, hsxlen: Xlen) -> Result<()> {
    hart::vmid_capability(hart::HartId::current()?).validate_vmid(vmid, hsxlen)
}

fn guest_vmid(context: GuestAddressSpace, hsxlen: Xlen) -> Result<usize> {
    if context.mode_for(hsxlen) == Some(0) && context.bits() != 0 {
        return Err(Error::NotSupported);
    }
    context.vmid_for(hsxlen).ok_or(Error::NotSupported)
}

/// Measures VMIDLEN in a paged context without exposing it to guest accesses.
///
/// # Safety
///
/// Run on an H hart in M-mode with MPRV clear, `hsxlen` matching the hart and
/// local interrupts disabled. Startup must exclusively own its guest CSRs;
/// no access may use the temporary context until the original one is restored.
pub(crate) unsafe fn probe_vmid_bits(irq: &irq::LocalIrqDisabled, hsxlen: Xlen) -> Option<u8> {
    let saved_hgatp = Hgatp::read();
    guest_vmid(saved_hgatp, hsxlen).ok()?;
    // SAFETY: Startup owns both CSRs under the caller's privilege and IRQ guarantees.
    let saved_vsatp = unsafe { make_vsatp_bare(irq) }.ok()?;
    let bits = paged_candidates(saved_hgatp, hsxlen).find_map(|candidate| {
        let probe = candidate.with_vmid(GuestAddressSpace::max_vmid_for(hsxlen), hsxlen)?;
        // SAFETY: Verified Bare vsatp and the caller's exclusion hold until restoration.
        let readback = unsafe { select_guest_context(probe) };
        vmid_bits_from_readback(candidate, readback, hsxlen)
    });
    // SAFETY: VS translation is still Bare, and both snapshots belong to this hart.
    unsafe { restore_guest_state(saved_hgatp, saved_vsatp) };
    bits
}

/// Executes `fence_fn` with `vmid` selected in `hgatp` under `hsxlen`.
///
/// # Safety
///
/// Call in M-mode with `MPRV` clear on a hart with H, with local interrupts
/// disabled and `hsxlen` matching the hart's supervisor register width.
/// The callback must only fence translations and must return normally so the
/// original address spaces can be restored.
unsafe fn with_guest_vmid(
    irq: &irq::LocalIrqDisabled,
    vmid: usize,
    hsxlen: Xlen,
    fence_fn: impl FnOnce(),
) -> Result<()> {
    let saved_hgatp = Hgatp::read();
    if guest_vmid(saved_hgatp, hsxlen)? == vmid {
        fence_fn();
        return Ok(());
    }
    // SAFETY: The caller masks local IRQs and keeps MPRV clear on this H hart.
    let saved_vsatp = unsafe { make_vsatp_bare(irq) }?;
    let selected = paged_candidates(saved_hgatp, hsxlen)
        .filter_map(|base| base.with_vmid(vmid, hsxlen))
        .any(|context| {
            // SAFETY: vsatp is verified Bare and the caller excludes guest accesses.
            // The candidate preserves the paged root or uses an inactive zero root.
            (unsafe { select_guest_context(context) }) == context
        });
    if selected {
        fence_fn();
    }
    // SAFETY: The callback only fences and returns. vsatp remains Bare and
    // both snapshots are from this hart under the original layout.
    unsafe { restore_guest_state(saved_hgatp, saved_vsatp) };
    selected.then_some(()).ok_or(Error::NotSupported)
}

/// Retains a paged root or tries supported paging encodings from canonical Bare.
fn paged_candidates(
    saved: GuestAddressSpace,
    hsxlen: Xlen,
) -> impl Iterator<Item = GuestAddressSpace> {
    let modes: &[GuestPagingMode] = match hsxlen {
        Xlen::X32 => &[GuestPagingMode::Sv32x4],
        Xlen::X64 => &[
            GuestPagingMode::Sv39x4,
            GuestPagingMode::Sv48x4,
            GuestPagingMode::Sv57x4,
        ],
    };
    let saved_mode = saved.mode_for(hsxlen);
    modes.iter().filter_map(move |&mode| {
        if saved_mode == Some(mode as u8) {
            Some(saved)
        } else if saved.bits() == 0 {
            // The caller keeps G-stage accesses inactive while selecting this root.
            GuestAddressSpace::paged(mode, 0)
        } else {
            None
        }
    })
}

/// Saves `vsatp` and verifies Bare before any G-stage change.
///
/// # Safety
///
/// Run in M-mode on an H hart with MPRV clear and local interrupts disabled.
/// Exclude all guest accesses and restore the saved `vsatp` before returning
/// to lower modes. This operation does not change `hgatp`.
unsafe fn make_vsatp_bare(_irq: &irq::LocalIrqDisabled) -> Result<AddressSpace> {
    let saved = Vsatp::read();
    let bare = AddressSpace::bare();
    // SAFETY: The caller serializes guest CSR updates and excludes guest accesses.
    unsafe { Vsatp::write(bare) };
    if Vsatp::read() == bare {
        return Ok(saved);
    }
    // SAFETY: hgatp is unchanged and the caller's exclusion still holds.
    unsafe { restore_vsatp(saved) };
    Err(Error::NotSupported)
}

/// Restores the original G-stage state before reactivating VS translation.
///
/// # Safety
///
/// Run in M-mode on an H hart with MPRV clear, local interrupts disabled and
/// guest accesses excluded. vsatp must remain Bare until hgatp is restored.
/// Both snapshots must come from this hart under its live layout; a Bare
/// `hgatp` snapshot must have all other fields zero.
unsafe fn restore_guest_state(saved_hgatp: GuestAddressSpace, saved_vsatp: AddressSpace) {
    // SAFETY: vsatp remains Bare; write the original context and synchronize it.
    let restored = unsafe { select_guest_context(saved_hgatp) };
    assert_eq!(restored, saved_hgatp, "RFENCE could not restore hgatp");
    // SAFETY: The original G-stage context was verified after synchronization.
    unsafe { restore_vsatp(saved_vsatp) };
}

/// Restores and verifies the target's VS-stage CSR.
///
/// # Safety
///
/// Run in M-mode on an H hart with MPRV clear, local interrupts disabled and
/// guest accesses excluded. The original G-stage context must be active and
/// the snapshot must be from this hart under the live layout.
unsafe fn restore_vsatp(saved: AddressSpace) {
    // SAFETY: The caller established the original G-stage context and excludes
    // guest accesses and conflicting CSR updates.
    unsafe { Vsatp::write(saved) };
    assert_eq!(Vsatp::read(), saved, "RFENCE could not restore vsatp");
}

/// Writes and synchronizes a temporary G-stage context before its readback.
///
/// # Safety
///
/// H is present, local interrupts are excluded, and `vsatp` is Bare with MPRV
/// clear. Keep guest accesses inactive until the original context is restored.
unsafe fn select_guest_context(context: GuestAddressSpace) -> GuestAddressSpace {
    // SAFETY: The caller excludes guest accesses while changing MODE or VMID.
    unsafe { Hgatp::write(context) };
    translation::hfence_gvma(None, None);
    Hgatp::read()
}
