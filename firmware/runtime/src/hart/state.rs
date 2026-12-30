//! Hart lifecycle state machine, parking loop, and start/stop/suspend transitions.

use core::sync::atomic::{AtomicU8, Ordering};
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

#[repr(u8)]
#[derive(Clone, Copy, Eq, PartialEq)]
enum Lifecycle {
    Stopped = 0,
    StartPending = 1,
    StartedSupervisor = 2,
    StartedMachine = 3,
    Suspended = 4,
    ResumePending = 5,
}

impl Lifecycle {
    #[inline]
    fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Stopped,
            1 => Self::StartPending,
            2 => Self::StartedSupervisor,
            3 => Self::StartedMachine,
            4 => Self::Suspended,
            5 => Self::ResumePending,
            _ => unreachable!("BUG: invalid hart lifecycle encoding"),
        }
    }

    #[inline]
    const fn as_hart_state(self) -> HartState {
        match self {
            Self::Stopped => HartState::Stopped,
            Self::StartPending => HartState::StartPending,
            Self::StartedSupervisor | Self::StartedMachine => HartState::Started,
            Self::Suspended => HartState::Suspended,
            Self::ResumePending => HartState::ResumePending,
        }
    }

    #[inline]
    const fn is_started(self) -> bool {
        matches!(self, Self::StartedSupervisor | Self::StartedMachine)
    }

    #[inline]
    const fn can_receive_ipi(self) -> bool {
        // A waking hart can take a pending IPI once it returns to supervisor mode.
        matches!(
            self,
            Self::StartedSupervisor | Self::Suspended | Self::ResumePending
        )
    }
}

struct HartSlot {
    lifecycle: AtomicU8,
    pending_start: SpinLock<Option<StageEntry>>,
}

impl HartSlot {
    const fn new() -> Self {
        Self {
            lifecycle: AtomicU8::new(Lifecycle::Stopped as u8),
            pending_start: SpinLock::new(None),
        }
    }

    #[inline]
    fn lifecycle(&self) -> Lifecycle {
        Lifecycle::from_u8(self.lifecycle.load(Ordering::Acquire))
    }

    fn set_lifecycle(&self, next: Lifecycle) {
        let _guard = self.pending_start.lock();
        self.lifecycle.store(next as u8, Ordering::Release);
    }

    fn stage_start(&self, entry: StageEntry) -> Result<()> {
        let mut pending = self.pending_start.lock();
        match self.lifecycle() {
            Lifecycle::Stopped => {
                *pending = Some(entry);
                self.lifecycle
                    .store(Lifecycle::StartPending as u8, Ordering::Release);
                Ok(())
            }
            state if state.is_started() => Err(Error::AlreadyAvailable),
            _ => Err(Error::InvalidState),
        }
    }

    fn cancel_start(&self) -> bool {
        let mut pending = self.pending_start.lock();
        if self.lifecycle() == Lifecycle::StartPending {
            *pending = None;
            self.lifecycle
                .store(Lifecycle::Stopped as u8, Ordering::Release);
            true
        } else {
            false
        }
    }

    fn take_start(&self) -> Option<StageEntry> {
        let mut pending = self.pending_start.lock();
        if self.lifecycle() != Lifecycle::StartPending {
            return None;
        }
        let stage = pending.take()?;
        let next = if stage.mode == Privilege::Machine {
            Lifecycle::StartedMachine
        } else {
            Lifecycle::StartedSupervisor
        };
        self.lifecycle.store(next as u8, Ordering::Release);
        Some(stage)
    }

    fn enter_suspend(&self) -> Result<Lifecycle> {
        let _guard = self.pending_start.lock();
        let previous = self.lifecycle();
        if !previous.is_started() {
            return Err(Error::InvalidState);
        }
        self.lifecycle
            .store(Lifecycle::Suspended as u8, Ordering::Release);
        Ok(previous)
    }
}

hart_local! {
    static HART_STATE: HartSlot = HartSlot::new();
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
        HART_STATE.get(self).lifecycle().as_hart_state()
    }

    /// Returns whether this hart can receive ordinary firmware IPIs.
    #[inline]
    pub fn can_receive_ipi(self) -> bool {
        HART_STATE.get(self).lifecycle().can_receive_ipi()
    }

    /// Requests that a stopped hart enter S-mode with its hart ID and `opaque` in `a0`/`a1`.
    ///
    /// Returns [`Error::InvalidAddress`] if `start_addr` is not aligned for the target hart.
    /// Before its ISA is known, Runtime assumes only the firmware's minimum ISA.
    pub fn start(self, start_addr: PhysAddr, opaque: usize) -> Result<()> {
        let pmp = PmpLayout::get().ok_or(Error::InvalidState)?;
        SupervisorMap::get()?.validate_entry(start_addr, self.instruction_alignment(), pmp)?;
        let entry = StageEntry::supervisor(start_addr, opaque);
        let slot = HART_STATE.get(self);
        slot.stage_start(entry)?;
        if let Err(error) = wakeup::wake_target(self)
            && slot.cancel_start()
        {
            return Err(error);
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
    HART_STATE
        .current()
        .stage_start(StageEntry::new(mode, entry, opaque))
        .map_err(|_| Error::InvalidState)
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

    let slot = HART_STATE.current();
    if !slot.lifecycle().is_started() {
        return Err(Error::InvalidState);
    }
    crate::sse::hart_stopping(HartId::current(), &irq);
    slot.set_lifecycle(Lifecycle::Stopped);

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
    let slot = HART_STATE.current();
    let previous = slot.enter_suspend()?;
    instruction::wait_for_interrupt();
    slot.set_lifecycle(previous);
    Ok(())
}

/// Stages a validated S-mode resume target, waits for wakeup, runs `on_resume`,
/// and enters S-mode directly via `mret`.
///
/// Returns [`Error::InvalidAddress`] if `resume_addr` is not aligned for the current hart.
pub fn suspend_non_retentive(resume_addr: PhysAddr, opaque: usize, on_resume: fn()) -> Result<!> {
    let irq = irq::disable_local();
    let slot = HART_STATE.current();
    if slot.lifecycle() != Lifecycle::StartedSupervisor {
        return Err(Error::InvalidState);
    }
    let pmp = PmpLayout::get().ok_or(Error::InvalidState)?;
    let hart = HartId::current();
    SupervisorMap::get()?.validate_entry(resume_addr, hart.instruction_alignment(), pmp)?;
    prepare_suspend(&irq)?;

    slot.set_lifecycle(Lifecycle::Suspended);
    instruction::wait_for_interrupt();
    slot.set_lifecycle(Lifecycle::ResumePending);

    on_resume();

    let stage = StageEntry::supervisor(resume_addr, opaque);
    // SAFETY: `resume_addr` was validated, `MIE` is masked, and `on_resume` completed.
    unsafe { stage.prepare_return(&irq) };
    slot.set_lifecycle(Lifecycle::StartedSupervisor);

    // SAFETY: Return CSRs are staged and local interrupts remain masked until `mret`.
    unsafe {
        irq::reset_nesting();
        stage.mret(hart.raw())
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
    HART_STATE.current().take_start()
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
