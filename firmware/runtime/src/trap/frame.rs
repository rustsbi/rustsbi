//! Saved integer context and immutable facts for one machine trap.

use csr::{
    Read,
    standard::isa::{
        privileged::machine::{Mstatus, Mtinst, Mtval, Mtval2},
        values::{
            status::{Endianness, Privilege, SupervisorPrivilege},
            trap::{CauseValue, Exception, TrapCause},
            xlen::Xlen,
        },
    },
};
use riscv_csr_spec::{ReadMode, WriteMode};

use super::Fault;
use crate::hart::HartId;

// The upper status fields live in mstatush on RV32 and in mstatus on RV64.
cfg_select! {
    target_arch = "riscv32" => {
        use riscv_csr_spec::standard::isa::privileged::machine::Mstatush as UpperStatus;

        impl TrapInfo {
            fn upper_status(&self) -> UpperStatus<ReadMode> {
                self.status_high
            }

            fn clear_guest_address(&mut self) {
                let mut high = self.status_high.into_write();
                high.set(UpperStatus::GVA, false);
                self.status_high = high.into_read();
            }

            pub(super) fn xlen(&self, privilege: Privilege) -> Option<Xlen> {
                matches!(privilege, Privilege::User | Privilege::Supervisor).then_some(Xlen::X32)
            }
        }

        impl TrapFrame {
            fn upper_status(&self) -> UpperStatus<WriteMode> {
                self.status_high
            }

            fn upper_status_mut(&mut self) -> &mut UpperStatus<WriteMode> {
                &mut self.status_high
            }

            pub(super) fn xlen(&self, privilege: Privilege) -> Option<Xlen> {
                matches!(privilege, Privilege::User | Privilege::Supervisor).then_some(Xlen::X32)
            }
        }
    }
    target_arch = "riscv64" => {
        use Mstatus as UpperStatus;

        impl TrapInfo {
            fn upper_status(&self) -> UpperStatus<ReadMode> {
                self.status
            }

            fn clear_guest_address(&mut self) {
                let mut status = self.status.into_write();
                status.set(UpperStatus::GVA, false);
                self.status = status.into_read();
            }

            pub(super) fn xlen(&self, privilege: Privilege) -> Option<Xlen> {
                match privilege {
                    Privilege::User => self.status.get(Mstatus::UXL).ok(),
                    Privilege::Supervisor => self.status.get(Mstatus::SXL).ok(),
                    Privilege::Machine => None,
                }
            }
        }

        impl TrapFrame {
            fn upper_status(&self) -> UpperStatus<WriteMode> {
                self.status
            }

            fn upper_status_mut(&mut self) -> &mut UpperStatus<WriteMode> {
                &mut self.status
            }

            pub(super) fn xlen(&self, privilege: Privilege) -> Option<Xlen> {
                match privilege {
                    Privilege::User => self.status.get(Mstatus::UXL).ok(),
                    Privilege::Supervisor => self.status.get(Mstatus::SXL).ok(),
                    Privilege::Machine => None,
                }
            }
        }
    }
}

impl TrapFrame {
    pub(super) fn leave_virtualization(&mut self) {
        self.set_virtualized(false);
    }

    pub(super) fn set_virtualized(&mut self, virtualized: bool) {
        self.upper_status_mut().set(UpperStatus::MPV, virtualized);
    }

    pub(super) fn is_virtualized(&self) -> bool {
        self.upper_status().get(UpperStatus::MPV)
    }

    pub(super) fn virtualized(&mut self) -> bool {
        self.upper_status_mut().get(UpperStatus::MPV)
    }

    /// Takes the saved landing-pad expectation from `MPELP`.
    ///
    /// Clearing `MPELP` lets `MRET` enter the supervisor handler with
    /// `NO_LP_EXPECTED`.
    pub(super) fn take_previous_landing_pad(&mut self) -> bool {
        let status = self.upper_status_mut();
        let previous = status.get(UpperStatus::MPELP);
        status.set(UpperStatus::MPELP, false);
        previous
    }

    pub(super) fn set_previous_landing_pad(&mut self, pending: bool) {
        self.upper_status_mut().set(UpperStatus::MPELP, pending);
    }

    /// Rewrites this frame to return into a VS trap vector while keeping `MPV` set.
    pub(super) fn enter_virtual_supervisor_trap(&mut self, entry_pc: usize) {
        self.status.set(Mstatus::MPP, Privilege::Supervisor);
        self.epc = entry_pc;
    }

    /// Rewrites this frame to enter an S/HS trap vector with supervisor trap status updated.
    pub(super) fn enter_supervisor_trap(
        &mut self,
        entry_pc: usize,
        previous: SupervisorPrivilege,
        previous_sie: bool,
        enable_double_trap: bool,
        has_landing_pad: bool,
    ) {
        self.status.set(Mstatus::SPIE, previous_sie);
        self.status.set(Mstatus::SIE, false);
        self.status.set(Mstatus::SPP, previous);
        if enable_double_trap {
            self.status.set(Mstatus::SDT, true);
        }
        if has_landing_pad {
            let landing_pad = self.take_previous_landing_pad();
            self.status.set(Mstatus::SPELP, landing_pad);
        }
        self.status.set(Mstatus::MPP, Privilege::Supervisor);
        self.leave_virtualization();
        self.epc = entry_pc;
    }
}

macro_rules! general_regs {
    ($($name:ident = $id:literal),* $(,)?) => {
        #[repr(C)]
        #[derive(Debug, Default)]
        pub(super) struct GeneralRegs {
            $(pub(super) $name: usize,)*
        }

        // Entry addresses integer registers by architectural register number.
        const _: () = {
            $(assert!(core::mem::offset_of!(GeneralRegs, $name)
                == ($id - 1) * size_of::<usize>());)*
            assert!(size_of::<GeneralRegs>() == 31 * size_of::<usize>());
        };

        impl GeneralRegs {
            pub(super) fn read(&self, id: u8) -> usize {
                match id {
                    0 => 0,
                    $($id => self.$name,)*
                    _ => unreachable!("invalid integer register"),
                }
            }

            pub(super) fn write(&mut self, id: u8, value: usize) {
                match id {
                    0 => {}
                    $($id => self.$name = value,)*
                    _ => unreachable!("invalid integer register"),
                }
            }
        }
    };
}

general_regs! {
    ra = 1, sp = 2, gp = 3, tp = 4,
    t0 = 5, t1 = 6, t2 = 7, s0 = 8, s1 = 9,
    a0 = 10, a1 = 11, a2 = 12, a3 = 13,
    a4 = 14, a5 = 15, a6 = 16, a7 = 17,
    s2 = 18, s3 = 19, s4 = 20, s5 = 21, s6 = 22,
    s7 = 23, s8 = 24, s9 = 25, s10 = 26, s11 = 27,
    t3 = 28, t4 = 29, t5 = 30, t6 = 31,
}

/// Original machine-trap facts captured at dispatch entry before any nested recovery.
#[derive(Clone, Copy, Debug)]
pub(super) struct TrapInfo {
    pub(super) epc: usize,
    pub(super) status: Mstatus<ReadMode>,
    #[cfg(target_pointer_width = "32")]
    pub(super) status_high: UpperStatus<ReadMode>,
    /// Whether this hart implements the H extension and supplied `mtval2`/`mtinst`.
    pub(super) has_hypervisor: bool,
    pub(super) cause: usize,
    pub(super) tval: usize,
    pub(super) tval2: usize,
    pub(super) instruction: usize,
}

/// Integer registers and machine state saved and restored by trap entry assembly.
// Entry must initialize every field before Rust borrows this frame.
#[repr(C)]
#[derive(Debug)]
pub(super) struct TrapFrame {
    pub(super) general: GeneralRegs,
    pub(super) epc: usize,
    pub(super) status: Mstatus<WriteMode>,
    #[cfg(target_pointer_width = "32")]
    pub(super) status_high: UpperStatus<WriteMode>,
    /// Clean Runtime stack top before entry, or zero for a nested Runtime trap.
    pub(super) runtime_stack: usize,
}

impl TrapInfo {
    /// Captures the original machine-trap CSRs and return status at dispatch entry.
    pub(super) fn capture(frame: &TrapFrame, cause: usize) -> Self {
        let has_hypervisor = HartId::current().has_hypervisor();
        let (tval2, instruction) = if has_hypervisor {
            (Mtval2::read().bits(), Mtinst::read().bits())
        } else {
            (0, 0)
        };
        Self {
            epc: frame.epc,
            status: frame.status.into_read(),
            #[cfg(target_pointer_width = "32")]
            status_high: frame.status_high.into_read(),
            has_hypervisor,
            cause,
            tval: Mtval::read().bits(),
            tval2,
            instruction,
        }
    }

    /// Replaces the trap metadata with a secondary emulation fault and clears `GVA`.
    pub(super) fn with_fault(mut self, fault: Fault) -> Self {
        self.clear_guest_address();
        self.cause = fault.cause.code();
        self.tval = fault.address.bits();
        self.tval2 = 0;
        self.instruction = 0;
        self
    }

    /// Escalates an unexpected exception into a double trap carrying `original` in `tval2`.
    pub(super) fn escalate_double_trap(mut self, original: Exception) -> Self {
        self.cause = Exception::DoubleTrap.code();
        self.tval2 = original.code();
        self
    }

    pub(super) fn status_bits(&self) -> u64 {
        let bits = self.status.bits() as u64;
        #[cfg(target_pointer_width = "32")]
        let bits = bits | (u64::from(self.status_high.bits()) << 32);
        bits
    }

    pub(super) fn cause(&self) -> TrapCause {
        CauseValue::from_bits(self.cause).cause(Xlen::NATIVE)
    }

    pub(super) fn previous_privilege(&self) -> Option<Privilege> {
        self.status.get(Mstatus::MPP).ok()
    }

    pub(super) fn supervisor_privilege(&self) -> Option<SupervisorPrivilege> {
        match self.previous_privilege()? {
            Privilege::User => Some(SupervisorPrivilege::User),
            Privilege::Supervisor => Some(SupervisorPrivilege::Supervisor),
            Privilege::Machine => None,
        }
    }

    /// Returns the saved non-virtualized S/U context's effective register width.
    pub(super) fn lower_xlen(&self) -> Option<Xlen> {
        if self.is_virtualized() {
            return None;
        }
        self.xlen(self.previous_privilege()?)
    }

    pub(super) fn is_virtualized(&self) -> bool {
        self.upper_status().get(UpperStatus::MPV)
    }

    pub(super) fn is_guest_address(&self) -> bool {
        self.upper_status().get(UpperStatus::GVA)
    }

    pub(super) fn supervisor_endianness(&self) -> Endianness {
        self.upper_status().get(UpperStatus::SBE)
    }
}

impl TrapFrame {
    pub(super) fn advance_pc(&mut self, length: usize, xlen: Xlen) {
        self.epc = match xlen {
            Xlen::X32 => (self.epc as u32).wrapping_add(length as u32) as i32 as usize,
            Xlen::X64 => self.epc.wrapping_add(length),
        };
    }
}
