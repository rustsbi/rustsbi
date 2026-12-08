//! Hart lifecycle state machine, parking loop, and start/stop/suspend transitions.

use csr::{
    Read,
    standard::isa::{privileged::machine::Misa, values::status::Privilege},
};

use super::{HartId, hart_local, stage::StageEntry, topology, wakeup};
use crate::{
    Error, Result, instruction, ipi, irq,
    memory::{PhysAddr, SupervisorMap},
    pmp::PmpLayout,
    sync::SpinLock,
};

#[derive(Clone, Copy)]
enum SlotState {
    Stopped,
    StartPending(StageEntry),
    Started { machine_payload: bool },
    Suspended,
    ResumePending,
}

hart_local! {
    static HART_STATE: SpinLock<SlotState> = SpinLock::new(SlotState::Stopped);
}

/// Protocol-independent hart lifecycle state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HartState {
    /// The hart is physically powered-up and executing normally.
    Started,
    /// The hart is waiting for a start, possibly in hardware reset.
    Stopped,
    /// Another hart requested a start from `Stopped`; the hart has yet to reach `Started`.
    StartPending,
    /// The hart is suspended and waiting for a wake event.
    Suspended,
    /// A wake event occurred in `Suspended`, and the hart is returning to `Started`.
    ResumePending,
}

impl HartId {
    /// Reads this hart's protocol-independent lifecycle state.
    #[inline]
    pub fn state(self) -> HartState {
        match *HART_STATE.get(self).lock() {
            SlotState::Started { .. } => HartState::Started,
            SlotState::Stopped => HartState::Stopped,
            SlotState::StartPending(_) => HartState::StartPending,
            SlotState::Suspended => HartState::Suspended,
            SlotState::ResumePending => HartState::ResumePending,
        }
    }

    /// Returns whether this hart can receive ordinary firmware IPIs.
    #[inline]
    pub fn can_receive_ipi(self) -> bool {
        matches!(
            *HART_STATE.get(self).lock(),
            SlotState::Started {
                machine_payload: false
            } | SlotState::Suspended
        )
    }

    /// Requests that a stopped hart enter S-mode with its hart ID and `opaque` in `a0`/`a1`.
    pub fn start(self, start_addr: PhysAddr, opaque: usize) -> Result<()> {
        let pmp = PmpLayout::get().ok_or(Error::InvalidState)?;
        SupervisorMap::get()?.validate_entry(start_addr, pmp)?;
        let entry = StageEntry::supervisor(start_addr, opaque);
        {
            let mut slot = HART_STATE.get(self).lock();
            match *slot {
                SlotState::Stopped => *slot = SlotState::StartPending(entry),
                SlotState::Started { .. } => return Err(Error::AlreadyAvailable),
                _ => return Err(Error::InvalidState),
            }
        }
        if let Err(error) = wakeup::wake_target(self) {
            let mut slot = HART_STATE.get(self).lock();
            if matches!(*slot, SlotState::StartPending(_)) {
                *slot = SlotState::Stopped;
                return Err(error);
            }
        }
        Ok(())
    }
}

/// Stages the initial boot entry for the current boot hart.
///
/// # Safety
///
/// Run on the boot hart before entering the park loop. The boot loader must
/// authorize execution at `entry` in `mode`.
pub(crate) unsafe fn stage_boot_entry(
    mode: Privilege,
    entry: PhysAddr,
    opaque: usize,
) -> Result<()> {
    if mode == Privilege::User && !Misa::read().has_extension('U') {
        return Err(Error::NotSupported);
    }
    let mut slot = HART_STATE.current().lock();
    if !matches!(*slot, SlotState::Stopped) {
        return Err(Error::InvalidState);
    }
    *slot = SlotState::StartPending(StageEntry::new(mode, entry, opaque));
    Ok(())
}

/// Parks the current hart until a start handoff arrives, then enters it via `mret`.
///
/// # Safety
///
/// Call in M-mode with local interrupts masked, trap vector installed, and
/// `sp`/`tp` initialized for this hart.
pub(crate) unsafe fn enter_park_loop() -> ! {
    // SAFETY: Caller masked local interrupts and is abandoning any prior frames.
    unsafe {
        irq::reset_nesting();
        park_loop();
    }
}

/// Stops the current hart and parks it in M-mode until the next start request.
pub fn stop() -> Result<!> {
    let irq = irq::disable_local();
    let ipi = ipi::get().ok_or(Error::Io)?;
    ipi.acknowledge(&irq)?;
    ipi.enable_interrupt(&irq);

    if !matches!(*HART_STATE.current().lock(), SlotState::Started { .. }) {
        return Err(Error::InvalidState);
    }
    crate::sse::hart_stopping(HartId::current(), &irq);
    *HART_STATE.current().lock() = SlotState::Stopped;

    // SAFETY: Local interrupts are masked and `Stopped` is published.
    unsafe {
        irq::reset_nesting();
        reset_stack_and_park()
    }
}

/// Waits for a wakeup and returns to the current supervisor context.
pub fn suspend_retentive() -> Result<()> {
    let irq = irq::disable_local();
    prepare_suspend(&irq)?;
    let previous = {
        let mut slot = HART_STATE.current().lock();
        let previous = *slot;
        if !matches!(previous, SlotState::Started { .. }) {
            return Err(Error::InvalidState);
        }
        *slot = SlotState::Suspended;
        previous
    };
    instruction::wait_for_interrupt();
    *HART_STATE.current().lock() = previous;
    Ok(())
}

/// Stages a validated S-mode resume target, waits for wakeup, runs `on_resume`,
/// and enters S-mode directly via `mret`.
pub fn suspend_non_retentive(resume_addr: PhysAddr, opaque: usize, on_resume: fn()) -> Result<!> {
    let irq = irq::disable_local();
    if !matches!(
        *HART_STATE.current().lock(),
        SlotState::Started {
            machine_payload: false
        }
    ) {
        return Err(Error::InvalidState);
    }
    let pmp = PmpLayout::get().ok_or(Error::InvalidState)?;
    SupervisorMap::get()?.validate_entry(resume_addr, pmp)?;
    prepare_suspend(&irq)?;

    *HART_STATE.current().lock() = SlotState::Suspended;
    instruction::wait_for_interrupt();
    *HART_STATE.current().lock() = SlotState::ResumePending;

    on_resume();

    let stage = StageEntry::supervisor(resume_addr, opaque);
    // SAFETY: `resume_addr` was validated, `MIE` is masked, and `on_resume` completed.
    unsafe { stage.prepare_return(&irq) };
    *HART_STATE.current().lock() = SlotState::Started {
        machine_payload: false,
    };

    let raw_id = HartId::current().raw();
    // SAFETY: Return CSRs are staged and local interrupts remain masked until `mret`.
    unsafe {
        irq::reset_nesting();
        stage.mret(raw_id)
    }
}

fn prepare_suspend(irq: &irq::DisabledLocalIrqGuard) -> Result<()> {
    let ipi = ipi::get().ok_or(Error::NotSupported)?;
    ipi.acknowledge(irq)?;
    ipi.process_pending(irq);
    ipi.enable_interrupt(irq);
    Ok(())
}

fn take_pending_start() -> Option<StageEntry> {
    let mut slot = HART_STATE.current().lock();
    let SlotState::StartPending(stage) = *slot else {
        return None;
    };
    *slot = SlotState::Started {
        machine_payload: stage.mode == Privilege::Machine,
    };
    Some(stage)
}

extern "C" fn park_loop() -> ! {
    // SAFETY: Entered from boot or `reset_stack_and_park` with MIE clear.
    let irq = unsafe { irq::DisabledLocalIrqGuard::assume_disabled() };
    let ipi = ipi::get();
    loop {
        // Acknowledge before observing state so a concurrent start's wakeup is never erased.
        if let Some(ipi) = ipi {
            ipi.acknowledge(&irq)
                .expect("BUG: could not acknowledge hart wake interrupt");
            instruction::fence_all();
        }
        let next_stage = take_pending_start();
        if let Some(ipi) = ipi {
            ipi.process_pending(&irq);
        }
        if let Some(stage) = next_stage {
            // SAFETY: Target was validated on `stage_boot_entry` or `HartId::start`.
            unsafe { stage.prepare_return(&irq) };
            let raw_id = HartId::current().raw();
            // SAFETY: Return CSRs are staged and `irq` keeps MIE clear until `mret`.
            unsafe {
                irq::reset_nesting();
                stage.mret(raw_id);
            }
        }
        if let Some(ipi) = ipi {
            ipi.enable_interrupt(&irq);
        }
        instruction::wait_for_interrupt();
    }
}

#[unsafe(naked)]
unsafe extern "C" fn reset_stack_and_park() -> ! {
    core::arch::naked_asm!(
        "call {locate}",
        "tail {park}",
        locate = sym topology::locate_stack,
        park = sym park_loop,
    );
}
