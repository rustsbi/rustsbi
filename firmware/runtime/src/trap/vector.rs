//! Machine trap vector (`mtvec`) installation and supervisor trap delegation.

#[cfg(target_pointer_width = "32")]
use csr::standard::isa::privileged::machine::{Medelegh, Mstatush};
use csr::{
    Read, Write,
    standard::isa::{
        privileged::machine::{self, Mideleg, Mie, Mstatus, Mtvec},
        values::{
            address::Address,
            trap::{Exception, ExceptionSet, Interrupt, InterruptSet},
            vector::{VectorBase, VectorMode},
        },
    },
};

#[cfg(target_pointer_width = "32")]
use super::entry::trap_entry_high;
use super::entry::{TrapEntryFn, trap_entry};
use crate::{Error, Result, instruction, irq::DisabledLocalIrqGuard};

/// Installs a standard trap vector matching this hart's CSR layout.
///
/// # Safety
///
/// Run in M-mode with a valid Runtime stack, `tp` initialized, and `mscratch` zero.
pub(crate) unsafe fn install_for_startup(irq: &DisabledLocalIrqGuard) -> Result<()> {
    // SAFETY: Startup owns the trap state and `trap_entry` uses only mandatory CSRs.
    unsafe {
        install(trap_entry, irq)?;
        let mut status = Mstatus::read().into_write();
        status.set(Mstatus::MPRV, false);
        #[cfg(target_pointer_width = "64")]
        status.set(Mstatus::MDT, false);
        Mstatus::write(status);
    }

    // The basic vector can recover from probing an absent `mstatush`.
    #[cfg(target_pointer_width = "32")]
    // SAFETY: The basic vector is installed with MPRV and mscratch clear.
    if let Ok(high) = unsafe { Mstatush::try_read() } {
        // SAFETY: The probe established `mstatush` availability and startup still owns `mtvec`.
        unsafe {
            let mut high = high.into_write();
            high.set(Mstatush::MDT, false);
            Mstatush::write(high);
            install(trap_entry_high, irq)?;
        }
    }
    Ok(())
}

/// Installs a Runtime-internal CPU erratum prologue wrapping a standard vector.
///
/// # Safety
///
/// Run in M-mode while owning `mtvec`. `vector` must preserve all interrupted
/// registers and jump directly to a standard Runtime trap entry.
#[cfg(target_arch = "riscv64")]
pub(crate) unsafe fn install_erratum_vector(
    vector: TrapEntryFn,
    irq: &DisabledLocalIrqGuard,
) -> Result<()> {
    // SAFETY: Caller guarantees ABI preservation and `mtvec` ownership.
    unsafe { install(vector, irq) }
}

/// Replaces `mtvec` with Runtime's stack-independent halt vector and masks all
/// machine interrupt sources before fatal panic reporting.
pub(super) fn install_halt(_irq: &DisabledLocalIrqGuard) {
    let mut vector = Mtvec::zero();
    vector.set(
        Mtvec::BASE,
        VectorBase::new(Address::from_bits(
            instruction::halt_hart as *const () as usize,
        ))
        .expect("aligned halt vector"),
    );
    vector.set(Mtvec::MODE, VectorMode::Direct);
    // SAFETY: `halt_hart` needs no stack and never returns.
    unsafe {
        Mtvec::write(vector);
        Mie::write(Mie::zero());
    }
}

/// Delegates supervisor traps while retaining the interrupts and exceptions Runtime handles.
///
/// # Safety
///
/// Run on a hart with S-mode during M-mode startup while owning the delegation CSRs.
pub(crate) unsafe fn delegate_supervisor_traps(_irq: &DisabledLocalIrqGuard) {
    const MACHINE_INTERRUPTS: usize = (1 << Interrupt::MachineSoftware.code())
        | (1 << Interrupt::MachineTimer.code())
        | (1 << Interrupt::MachineExternal.code());

    // SAFETY: Startup owns delegation before lower-mode entry.
    unsafe { Mideleg::write(InterruptSet::from_bits(!MACHINE_INTERRUPTS)) };
    let delegated = Mideleg::read().bits();
    assert_eq!(
        delegated & MACHINE_INTERRUPTS,
        0,
        "machine interrupts were delegated to S-mode: mideleg={delegated:#x}"
    );

    let mut exceptions = ExceptionSet::from_bits(u64::MAX);
    for exception in [
        Exception::SupervisorEcall,
        Exception::LoadMisaligned,
        Exception::StoreMisaligned,
        Exception::IllegalInstruction,
        Exception::LoadAccess,
        Exception::StoreAccess,
    ] {
        exceptions.set(exception, false);
    }
    // SAFETY: Startup owns the delegation CSRs in M-mode.
    unsafe { machine::write_medeleg_word(exceptions) };
    #[cfg(target_pointer_width = "32")]
    {
        // SAFETY: `.ex_table` handles implementations without `medelegh`.
        let _ = unsafe { Medelegh::try_write((exceptions.bits() >> 32) as u32) };
    }
}

fn direct_vector_address() -> Option<usize> {
    let vector = Mtvec::read();
    (vector.get(Mtvec::MODE) == Ok(VectorMode::Direct))
        .then(|| vector.get(Mtvec::BASE).address().bits())
}

unsafe fn install(entry: TrapEntryFn, _irq: &DisabledLocalIrqGuard) -> Result<()> {
    let address = entry as usize;
    let base = VectorBase::new(Address::from_bits(address)).expect("aligned trap vector");
    let mut vector = Mtvec::zero();
    vector.set(Mtvec::BASE, base);
    vector.set(Mtvec::MODE, VectorMode::Direct);
    // SAFETY: Caller supplies a Runtime trap entry and owns `mtvec`.
    unsafe { Mtvec::write(vector) };
    if direct_vector_address() != Some(address) {
        return Err(Error::NotSupported);
    }
    Ok(())
}
