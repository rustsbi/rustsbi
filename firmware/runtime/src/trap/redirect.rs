//! Synchronous exception forwarding to S/HS or VS.

use csr::{
    Read, Write,
    standard::isa::{
        privileged::{
            hypervisor::{Henvcfg, Hstatus, Htinst, Htval, read_hedeleg_bit},
            machine::Mstatus,
            supervisor::{Scause, Sepc, Stval, Stvec},
            virtual_supervisor::{Vscause, Vsepc, Vsstatus, Vstval, Vstvec},
        },
        values::{
            address::Address,
            status::{Privilege, SupervisorPrivilege},
            trap::{CauseValue, Exception, TrapCause, TrapInstructionBits, TrapValueBits},
            xlen::Xlen,
        },
    },
};

use super::{
    dispatch,
    frame::{TrapFrame, TrapInfo},
    sse,
};
use crate::{
    Error, Result,
    hart::{
        HartId,
        supervisor_feature::{self, SupervisorFeature},
    },
    irq::DisabledLocalIrqGuard,
};

/// Prepares the supervisor trap state and return PC for the interrupted hart.
///
/// # Safety
///
/// Run inside Runtime trap dispatch with `MPRV` clear and the original
/// interrupted context preserved in `frame` and `trap`.
pub(super) unsafe fn forward(
    frame: &mut TrapFrame,
    mut trap: TrapInfo,
    irq: &DisabledLocalIrqGuard,
) -> Result<()> {
    let TrapCause::Exception(mut exception) = trap.cause() else {
        return Err(Error::InvalidParam);
    };
    let supervisor_xlen = trap
        .xlen(Privilege::Supervisor)
        .ok_or(Error::NotSupported)?;
    let privilege = trap.supervisor_privilege().ok_or(Error::InvalidParam)?;
    let menvcfg_dte =
        SupervisorFeature::DoubleTrap.is_supported() && supervisor_feature::double_trap_enabled();
    let henvcfg_dte = if trap.is_virtualized() {
        // SAFETY: Virtualized origin establishes H, and `.ex_table` handles absent `henvcfg`.
        unsafe { Henvcfg::try_read() }
            .ok()
            .is_some_and(|cfg| cfg.get(Henvcfg::DTE))
    } else {
        false
    };
    let has_zicfilp = HartId::current().supports_supervisor_feature(SupervisorFeature::LandingPad);

    // SAFETY: Virtualized origin establishes H.
    if trap.is_virtualized() && unsafe { read_hedeleg_bit(exception) }.unwrap_or(false) {
        let vs_double_trap = menvcfg_dte && henvcfg_dte;
        // SAFETY: H is present and local interrupts are disabled.
        if unsafe {
            forward_to_vs(
                frame,
                &trap,
                exception,
                privilege,
                supervisor_xlen,
                vs_double_trap,
                has_zicfilp,
            )?
        } {
            return Ok(());
        }
        trap = trap.escalate_double_trap(exception);
        exception = Exception::DoubleTrap;
    }

    // SAFETY: S/HS forwarding runs inside trap dispatch with local interrupts masked.
    unsafe {
        forward_to_supervisor(
            frame,
            &trap,
            exception,
            privilege,
            supervisor_xlen,
            menvcfg_dte,
            has_zicfilp,
            irq,
        )
    }
}

unsafe fn forward_to_vs(
    frame: &mut TrapFrame,
    trap: &TrapInfo,
    exception: Exception,
    privilege: SupervisorPrivilege,
    supervisor_xlen: Xlen,
    vs_double_trap: bool,
    has_zicfilp: bool,
) -> Result<bool> {
    let mut status = Vsstatus::read().into_write();
    if vs_double_trap && status.get(Vsstatus::SDT) {
        return Ok(false);
    }
    let guest_xlen = match supervisor_xlen {
        #[cfg(target_pointer_width = "64")]
        Xlen::X64 => Hstatus::read()
            .get(Hstatus::VSXL)
            .map_err(|_| Error::NotSupported)?,
        _ => Xlen::X32,
    };
    let cause = CauseValue::from_cause(TrapCause::Exception(exception), guest_xlen)
        .ok_or(Error::NotSupported)?;
    status.set(Vsstatus::SPIE, status.get(Vsstatus::SIE));
    status.set(Vsstatus::SIE, false);
    status.set(Vsstatus::SPP, privilege);
    if vs_double_trap {
        status.set(Vsstatus::SDT, true);
    }
    if has_zicfilp {
        status.set(Vsstatus::SPELP, frame.take_previous_landing_pad());
    }
    // SAFETY: H is present and VS can accept this exception.
    unsafe {
        Vsepc::write(Address::from_bits(trap.epc));
        Vscause::write(cause);
        Vstval::write(TrapValueBits::from_bits(trap.tval));
        Vsstatus::write(status);
    }
    frame.enter_virtual_supervisor_trap(Vstvec::read().get(Vstvec::BASE).address().bits());
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
unsafe fn forward_to_supervisor(
    frame: &mut TrapFrame,
    trap: &TrapInfo,
    exception: Exception,
    privilege: SupervisorPrivilege,
    supervisor_xlen: Xlen,
    menvcfg_dte: bool,
    has_zicfilp: bool,
    irq: &DisabledLocalIrqGuard,
) -> Result<()> {
    if menvcfg_dte && trap.status.get(Mstatus::SDT) {
        if sse::double_trap(frame, trap, irq) {
            return Ok(());
        }
        let double_trap = trap.escalate_double_trap(exception);
        dispatch::fatal_double_trap(&frame.general, &double_trap, irq);
    }
    let cause = CauseValue::from_cause(TrapCause::Exception(exception), supervisor_xlen)
        .ok_or(Error::NotSupported)?;
    if trap.has_hypervisor {
        // SAFETY: H is present on this hart and local interrupts are excluded.
        unsafe {
            let mut status = Hstatus::read().into_write();
            status.set(Hstatus::SPV, trap.is_virtualized());
            if trap.is_virtualized() {
                status.set(Hstatus::SPVP, privilege);
            }
            status.set(Hstatus::GVA, trap.is_guest_address());
            Hstatus::write(status);
            Htval::write(TrapValueBits::from_bits(trap.tval2));
            Htinst::write(TrapInstructionBits::from_bits(trap.instruction));
        }
    }
    // SAFETY: S/HS can accept this exception and local interrupts are excluded.
    unsafe {
        Sepc::write(Address::from_bits(trap.epc));
        Scause::write(cause);
        Stval::write(TrapValueBits::from_bits(trap.tval));
    }
    frame.enter_supervisor_trap(
        Stvec::read().get(Stvec::BASE).address().bits(),
        privilege,
        trap.status.get(Mstatus::SIE),
        menvcfg_dte,
        has_zicfilp,
    );
    Ok(())
}
