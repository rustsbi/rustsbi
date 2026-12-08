//! Transition into a staged next-stage execution context via `mret`.

#[cfg(target_pointer_width = "32")]
use csr::standard::isa::privileged::machine::Mstatush;
use csr::{
    Read, Write, WriteMode,
    standard::isa::{
        privileged::{
            machine::{Mepc, Mstatus},
            supervisor::{Satp, Sie},
        },
        values::{
            address::{Address, AddressSpace},
            status::Privilege,
        },
    },
};

use super::topology;
use crate::{ipi, irq::DisabledLocalIrqGuard, memory::PhysAddr};

/// Target privilege mode, entry address, and SBI `a1` argument for a staged start or resume.
///
/// `mode = Privilege::Machine` is permitted only for the trusted initial boot
/// handoff; S/VS-triggered HSM starts and non-retentive resumes always target
/// `Privilege::Supervisor`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StageEntry {
    pub(crate) mode: Privilege,
    pub(crate) entry: PhysAddr,
    pub(crate) opaque: usize,
}

impl StageEntry {
    pub(crate) const fn new(mode: Privilege, entry: PhysAddr, opaque: usize) -> Self {
        Self {
            mode,
            entry,
            opaque,
        }
    }

    pub(crate) const fn supervisor(entry: PhysAddr, opaque: usize) -> Self {
        Self {
            mode: Privilege::Supervisor,
            entry,
            opaque,
        }
    }

    fn set_return_status(&self, status: &mut Mstatus<WriteMode>) {
        status.set(Mstatus::MPP, self.mode);
        status.set(Mstatus::MPIE, true);
        status.set(Mstatus::SIE, false);
    }

    /// Prepares this hart's CSRs to enter `self` via `mret`.
    ///
    /// # Safety
    ///
    /// Run in M-mode with `MPRV` clear, trap vector installed, and local
    /// interrupts masked. The next stage must be authorized in `self.mode`.
    pub(super) unsafe fn prepare_return(&self, irq: &DisabledLocalIrqGuard) {
        // SAFETY: Caller owns and is replacing the outgoing supervisor context.
        unsafe { clear_supervisor_entry_state(irq) };

        #[cfg(target_pointer_width = "32")]
        // SAFETY: `.ex_table` recovers optional RV32 `mstatush` probes.
        if let Ok(high) = unsafe { Mstatush::try_read() } {
            let mut high = high.into_write();
            high.set(Mstatush::MPV, false);
            high.set(Mstatush::MPELP, false);
            // SAFETY: High word exists and Runtime owns outgoing trap state.
            unsafe { Mstatush::write(high) };
        }

        let mut status = Mstatus::read().into_write();
        self.set_return_status(&mut status);
        #[cfg(target_pointer_width = "64")]
        {
            status.set(Mstatus::MPV, false);
            status.set(Mstatus::MPELP, false);
        }
        // SAFETY: Runtime owns return CSRs and supplies an authorized entry.
        unsafe {
            Mstatus::write(status);
            Mepc::write(Address::from_bits(self.entry.as_usize()));
        }
    }

    /// Enters this staged target after [`Self::prepare_return`] has configured return CSRs.
    ///
    /// # Safety
    ///
    /// [`Self::prepare_return`] must have staged return CSRs for `self` on the current
    /// hart with interrupts still disabled and IRQ nesting reset.
    pub(super) unsafe fn mret(self, hart_id: usize) -> ! {
        // SAFETY: Return CSRs are prepared and current call chain is discarded.
        unsafe { mret_to_stage(hart_id, self.opaque) }
    }
}

unsafe fn clear_supervisor_entry_state(irq: &DisabledLocalIrqGuard) {
    // SAFETY: Caller owns and is replacing the outgoing supervisor context.
    unsafe {
        Sie::write(Sie::zero());
        Satp::write(AddressSpace::bare());
    }
    if let Some(ipi) = ipi::get() {
        ipi.enable_interrupt(irq);
    }
}

/// Hands off with only SBI entry arguments retained in general registers.
#[unsafe(naked)]
unsafe extern "C" fn mret_to_stage(hart_id: usize, opaque: usize) -> ! {
    core::arch::naked_asm!(
        // Publish the clean Runtime stack top (with `tp` header at `0(sp)`) in `mscratch`.
        "call {locate}",
        "csrw mscratch, sp",
        "fence.i",
        "li ra, 0",
        "li sp, 0",
        "li gp, 0",
        "li tp, 0",
        "li t0, 0",
        "li t1, 0",
        "li t2, 0",
        "li s0, 0",
        "li s1, 0",
        "li a2, 0",
        "li a3, 0",
        "li a4, 0",
        "li a5, 0",
        "li a6, 0",
        "li a7, 0",
        "li s2, 0",
        "li s3, 0",
        "li s4, 0",
        "li s5, 0",
        "li s6, 0",
        "li s7, 0",
        "li s8, 0",
        "li s9, 0",
        "li s10, 0",
        "li s11, 0",
        "li t3, 0",
        "li t4, 0",
        "li t5, 0",
        "li t6, 0",
        "mret",
        locate = sym topology::locate_stack,
    );
}
