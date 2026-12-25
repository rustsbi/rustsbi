//! Machine trap classification and selection of the handling path.

use csr::{
    Read, Write,
    standard::isa::{
        privileged::machine::{Mcause, Mepc, Mtinst, Mtval, Mtval2},
        values::{
            address::Address,
            status::Privilege,
            trap::{
                CauseValue, Exception, Interrupt, TrapCause, TrapInstructionBits, TrapValueBits,
            },
        },
    },
};

use super::{
    Error, ecall, emulate,
    ex_table::ExTable,
    frame::{GeneralRegs, TrapFrame, TrapInfo},
    observe_exception, redirect, sse, vector,
};
use crate::{ipi, irq::DisabledLocalIrqGuard, timer};

/// Dispatches the current hart's saved machine trap.
///
/// # Safety
///
/// 1. Enter through `entry` with a complete, matching trap frame on the Runtime stack.
/// 2. Keep `MIE` and `MPRV` clear, `mscratch` zero, and `tp` initialized on entry.
#[rustc_align(32)]
pub(super) unsafe extern "C" fn trap_dispatch(frame: &mut TrapFrame) {
    // SAFETY: Hardware trap entry clears MIE and Runtime keeps it clear throughout dispatch.
    let irq = unsafe { DisabledLocalIrqGuard::assume_disabled() };
    let cause = Mcause::read().bits();

    // Fast path for S-mode / HS-mode SBI ecalls: skip reading `mtval`/`mtval2`/`mtinst`.
    if cause == Exception::SupervisorEcall.code()
        && !frame.is_virtualized()
        && let Some(xlen) = frame.xlen(Privilege::Supervisor)
    {
        if super::OBSERVE_SBI_CALLS.load(core::sync::atomic::Ordering::Relaxed) {
            observe_exception(Exception::SupervisorEcall);
        }
        ecall::handle(frame, xlen, &irq);
        sse::deliver(frame, &irq);
        return;
    }

    // SAFETY: The saved frame and interrupt guard are still live.
    unsafe { dispatch_other(frame, cause, irq) }
}

// Keep the register spills and stack space for emulation out of SBI calls.
#[inline(never)]
unsafe fn dispatch_other(frame: &mut TrapFrame, cause: usize, irq: DisabledLocalIrqGuard) {
    let info = TrapInfo::capture(frame, cause);

    match info.cause() {
        TrapCause::Interrupt(interrupt) => {
            let result = match interrupt {
                Interrupt::MachineSoftware | Interrupt::MachineExternal => {
                    ipi::get().map_or(Ok(()), |device| {
                        if device.acknowledge_source(interrupt, &irq)? {
                            device.process_pending(&irq);
                        }
                        Ok(())
                    })
                }
                Interrupt::MachineTimer => {
                    timer::on_interrupt(&irq);
                    Ok(())
                }
                Interrupt::CounterOverflow if crate::sse::pmu_overflow(&irq) => Ok(()),
                _ => fatal(&frame.general, &info, None, &irq),
            };
            if let Err(error) = result {
                fatal(&frame.general, &info, Some(error), &irq);
            }
        }
        TrapCause::Exception(exception) => {
            if exception == Exception::DoubleTrap && !info.is_virtualized() {
                if sse::double_trap(frame, &info, &irq) {
                    return;
                }
                let info = TrapInfo {
                    tval2: Mtval2::read().bits(),
                    ..info
                };
                fatal(&frame.general, &info, None, &irq);
            }
            match info.previous_privilege() {
                Some(Privilege::Machine) => {
                    let Some(pc) = ExTable::find_recovery_pc(info.epc) else {
                        fatal(&frame.general, &info, None, &irq);
                    };
                    frame.epc = pc;
                    return;
                }
                Some(Privilege::User | Privilege::Supervisor) => {}
                None => fatal(&frame.general, &info, None, &irq),
            }
            // SAFETY: Entry preserved the return context with local IRQs masked.
            unsafe { handle_lower_exception(frame, &info, exception, &irq) };
        }
    }
    sse::deliver(frame, &irq);
}

unsafe fn handle_lower_exception(
    frame: &mut TrapFrame,
    info: &TrapInfo,
    exception: Exception,
    irq: &DisabledLocalIrqGuard,
) {
    observe_exception(exception);
    let result = if info.is_virtualized() {
        Err(Error::Unsupported)
    } else {
        match exception {
            Exception::IllegalInstruction => emulate::time_read(frame, info),
            Exception::LoadMisaligned => emulate::load(frame, info),
            Exception::StoreMisaligned => emulate::store(frame, info),
            _ => Err(Error::Unsupported),
        }
    };
    if let Err(error) = result {
        let trap = match error {
            Error::Fault(fault) => info.with_fault(fault),
            Error::Unsupported => *info,
            Error::Runtime(error) => fatal(&frame.general, info, Some(error), irq),
        };
        // SAFETY: Dispatch retains the original context with MIE and MPRV clear.
        if let Err(error) = unsafe { redirect::forward(frame, trap, irq) } {
            fatal(&frame.general, info, Some(error), irq);
        }
    }
}

#[cold]
pub(super) fn fatal_double_trap(
    registers: &GeneralRegs,
    info: &TrapInfo,
    irq: &DisabledLocalIrqGuard,
) -> ! {
    // SAFETY: SDT was set, so Ssdbltrp supplies mtval2.
    unsafe {
        Mepc::write(Address::from_bits(info.epc));
        Mcause::write(CauseValue::from_bits(info.cause));
        Mtval::write(TrapValueBits::from_bits(info.tval));
        Mtval2::write(TrapValueBits::from_bits(info.tval2));
        if info.has_hypervisor {
            Mtinst::write(TrapInstructionBits::from_bits(info.instruction));
        }
    }
    fatal(registers, info, None, irq)
}

#[cold]
fn fatal(
    registers: &GeneralRegs,
    info: &TrapInfo,
    error: Option<crate::Error>,
    irq: &DisabledLocalIrqGuard,
) -> ! {
    vector::install_halt(irq);
    panic!(
        "unhandled machine trap: pc={:#x}, status={:#x}, cause={:#x}, tval={:#x}, tval2={:#x}, instruction={:#x}, error={error:?}\n{:#x?}",
        info.epc,
        info.status_bits(),
        info.cause,
        info.tval,
        info.tval2,
        info.instruction,
        registers,
    )
}
