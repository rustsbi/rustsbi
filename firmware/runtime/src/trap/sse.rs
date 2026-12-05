//! Supervisor software-event entry and completion in Runtime's trap frame.

use csr::{
    Read, Write,
    standard::isa::{
        privileged::{hypervisor::Hstatus, machine::Mstatus, supervisor::Sepc},
        values::{
            address::Address,
            status::{Privilege, SupervisorPrivilege},
            xlen::Xlen,
        },
    },
};

use super::frame::{TrapFrame, TrapInfo};
use crate::sse::{self, Interrupted};

const SPP: usize = 1 << 0;
const SPIE: usize = 1 << 1;
const SPV: usize = 1 << 2;
const SPVP: usize = 1 << 3;
const SPELP: usize = 1 << 4;
const SDT: usize = 1 << 5;

fn supervisor_privilege(supervisor: bool) -> SupervisorPrivilege {
    if supervisor {
        SupervisorPrivilege::Supervisor
    } else {
        SupervisorPrivilege::User
    }
}

fn return_pc(pc: usize, xlen: Xlen) -> usize {
    match xlen {
        Xlen::X32 => pc as i32 as usize,
        Xlen::X64 => pc,
    }
}

/// Delivers the highest-priority pending event before returning below M-mode.
pub(super) fn deliver(frame: &mut TrapFrame, info: &TrapInfo) -> bool {
    if !sse::has_ready_harts() {
        return false;
    }
    let privilege = match frame.status.get(Mstatus::MPP) {
        Ok(Privilege::Supervisor) => SupervisorPrivilege::Supervisor,
        Ok(Privilege::User) => SupervisorPrivilege::User,
        _ => return false,
    };
    let Some(xlen) = info.xlen(Privilege::Supervisor) else {
        return false;
    };
    let Some((hart, pc, arg)) = sse::take_pending(|| {
        let mut flags = 0;
        if frame.status.get(Mstatus::SPP) == SupervisorPrivilege::Supervisor {
            flags |= SPP;
        }
        if frame.status.get(Mstatus::SPIE) {
            flags |= SPIE;
        }
        if info.has_hypervisor {
            let status = Hstatus::read();
            if status.get(Hstatus::SPV) {
                flags |= SPV;
            }
            if status.get(Hstatus::SPVP) == SupervisorPrivilege::Supervisor {
                flags |= SPVP;
            }
        }
        if frame.status.get(Mstatus::SPELP) {
            flags |= SPELP;
        }
        if frame.status.get(Mstatus::SDT) {
            flags |= SDT;
        }
        Interrupted {
            sepc: Sepc::read().bits(),
            flags,
            a6: frame.general.a6,
            a7: frame.general.a7,
        }
    }) else {
        return false;
    };

    let (landing_pad, double_trap) = sse::trap_features(hart);
    if info.has_hypervisor {
        let virtualized = frame.virtualized();
        let mut status = Hstatus::read().into_write();
        status.set(Hstatus::SPV, virtualized);
        if virtualized {
            status.set(Hstatus::SPVP, privilege);
        }
        // SAFETY: The H extension is present and Runtime owns this trap frame.
        unsafe { Hstatus::write(status) };
    }
    // SAFETY: Runtime owns the current hart's trap context with MIE clear.
    unsafe { Sepc::write(Address::from_bits(frame.epc)) };
    frame.status.set(Mstatus::SPP, privilege);
    frame
        .status
        .set(Mstatus::SPIE, frame.status.get(Mstatus::SIE));
    frame.status.set(Mstatus::SIE, false);
    if landing_pad {
        let pending = frame.take_previous_landing_pad();
        frame.status.set(Mstatus::SPELP, pending);
    }
    if double_trap {
        frame.status.set(Mstatus::SDT, true);
    }
    frame.status.set(Mstatus::MPP, Privilege::Supervisor);
    frame.leave_virtualization();
    frame.epc = return_pc(pc, xlen);
    frame.general.a6 = hart.as_usize();
    frame.general.a7 = arg;
    true
}

pub(super) fn double_trap(frame: &mut TrapFrame, info: &TrapInfo) -> bool {
    !info.virtualized()
        && info.origin() == Ok(Privilege::Supervisor)
        && info.xlen(Privilege::Supervisor).is_some()
        && sse::queue_double_trap()
        && deliver(frame, info)
}

/// Restores the interrupted context without writing SBI result registers.
pub(super) fn complete(frame: &mut TrapFrame, info: &TrapInfo, xlen: Xlen) -> bool {
    let Some((hart, saved)) = sse::complete_current() else {
        return false;
    };
    let (landing_pad, double_trap) = sse::trap_features(hart);
    frame.epc = return_pc(Sepc::read().bits(), xlen);
    let privilege = match frame.status.get(Mstatus::SPP) {
        SupervisorPrivilege::Supervisor => Privilege::Supervisor,
        SupervisorPrivilege::User => Privilege::User,
    };
    frame.status.set(Mstatus::MPP, privilege);
    if info.has_hypervisor {
        let mut status = Hstatus::read().into_write();
        frame.set_virtualized(status.get(Hstatus::SPV));
        status.set(Hstatus::SPV, saved.flags & SPV != 0);
        status.set(Hstatus::SPVP, supervisor_privilege(saved.flags & SPVP != 0));
        // SAFETY: The H extension is present and Runtime owns this trap frame.
        unsafe { Hstatus::write(status) };
    }
    if landing_pad {
        frame.set_previous_landing_pad(frame.status.get(Mstatus::SPELP));
        frame.status.set(Mstatus::SPELP, saved.flags & SPELP != 0);
    }
    if double_trap {
        frame.status.set(Mstatus::SDT, saved.flags & SDT != 0);
    }
    frame
        .status
        .set(Mstatus::SIE, frame.status.get(Mstatus::SPIE));
    frame.status.set(Mstatus::SPIE, saved.flags & SPIE != 0);
    frame
        .status
        .set(Mstatus::SPP, supervisor_privilege(saved.flags & SPP != 0));
    frame.general.a6 = saved.a6;
    frame.general.a7 = saved.a7;
    // SAFETY: Runtime owns the current hart's trap context with MIE clear.
    unsafe { Sepc::write(Address::from_bits(saved.sepc)) };
    true
}
