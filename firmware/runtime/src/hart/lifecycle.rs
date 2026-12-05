//! Hart start, stop, and suspend state transitions.

use crate::boot::{NextStage, StageContextReady, warmboot};
use crate::{Error, Result, instruction, ipi, irq};
use csr::standard::isa::values::status::Privilege;

use super::{HartId, StartError, state};

/// Hart lifecycle states reported by Runtime.
///
/// See the [SBI HSM state table](https://github.com/riscv-non-isa/riscv-sbi-doc/blob/v3.0/src/ext-hsm.adoc#L8-L40).
/// Runtime currently does not report `STOP_PENDING` or `SUSPEND_PENDING`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HartState {
    /// The hart is physically powered-up and executing normally.
    Started,
    /// The hart is not executing in supervisor-mode or any lower privilege mode.
    Stopped,
    /// Another hart requested a start from `Stopped`; the hart has yet to reach `Started`.
    StartPending,
    /// The hart is in a platform-specific suspend state, retentive or non-retentive.
    Suspended,
    /// A wake event occurred in `Suspended`, and the hart is returning to `Started`.
    ResumePending,
}

/// Work observed by the machine software/external interrupt transport.
pub(crate) enum HartEvent {
    /// A loader handoff or a supervisor hart start.
    Start(NextStage),
    /// A request to park the current hart until another start arrives.
    Park,
    /// No start or park event is pending.
    None,
}

/// Sets the boot hart's initial execution target.
///
/// # Safety
///
/// Run on the boot hart before it enters the next stage. The boot loader must
/// authorize execution at `start_addr` in `next_mode`.
/// An M-mode payload must uphold the firmware's live Rust memory invariants.
pub unsafe fn set_boot_target(
    start_addr: usize,
    opaque: usize,
    next_mode: Privilege,
) -> Result<()> {
    let state = state::current();
    let Ok(entry) = state.try_claim_start() else {
        return Err(Error::Busy);
    };
    entry.insert(NextStage {
        start_addr,
        opaque,
        next_mode,
    });
    Ok(())
}

/// Requests that a stopped hart enter S-mode with its hart ID and `opaque` in a0 and a1.
///
/// Success means the start handoff has been published. The target hart may
/// still be waiting to consume it.
///
/// # Errors
///
/// Returns an error if the target is not stopped or the wake request fails.
pub fn start(hart: HartId, start_addr: usize, opaque: usize) -> Result<(), StartError> {
    let entry = state::of(hart).try_claim_start()?;
    if let Err(error) = super::wakeup::wake(hart) {
        entry.cancel_start();
        return Err(StartError::Wakeup(error));
    }
    entry.insert(NextStage::supervisor(start_addr, opaque));
    Ok(())
}

/// Stops the current hart and parks it in M-mode until the next start request.
///
/// # Errors
///
/// - [`Error::NotReady`] if trap recovery is unavailable.
/// - [`Error::IoError`] if the firmware IPI device is unavailable.
/// - [`Error::InvalidState`] if the hart is not started.
/// - Propagates errors from IPI acknowledgement.
pub fn stop_current() -> Result<!> {
    enter_warmboot(|irq| {
        let ipi = ipi::get().ok_or(Error::IoError)?;
        ipi.acknowledge(irq)?;
        ipi.enable_interrupt(irq);
        let (hart, state) = state::current_with_id();
        if state.get() != HartState::Started {
            return Err(Error::InvalidState);
        }
        crate::sse::hart_stopping(hart, irq);
        state
            .try_mark_stopped(irq)
            .map_err(|_| Error::InvalidState)
    })
}

/// Reads a hart's protocol-independent lifecycle state.
#[inline]
pub fn status(hart: HartId) -> HartState {
    state::of(hart).get()
}

/// Waits for a wakeup and returns to the current supervisor context.
pub fn suspend_current_retentive() -> Result<()> {
    irq::with_local_disabled(|irq| {
        let state = state::current();
        prepare_suspend(irq)?;
        let suspend = state
            .try_suspend_retentive(irq)
            .map_err(|_| Error::InvalidState)?;
        instruction::wait_for_interrupt();
        suspend.finish().map_err(|_| Error::InvalidState)
    })
}

/// Stages the validated S-mode entry, waits for wakeup, and enters warmboot.
///
/// Warmboot calls `prepare_resume` with MIE masked before entering S-mode.
/// Success discards the current call chain without running destructors.
pub fn suspend_current_nonretentive(
    resume_addr: usize,
    opaque: usize,
    prepare_resume: fn(),
) -> Result<!> {
    enter_warmboot(|irq| {
        let state = state::current();
        prepare_suspend(irq)?;
        state
            .try_suspend_nonretentive(irq, NextStage::supervisor(resume_addr, opaque), prepare_resume)
            .map_err(|_| Error::InvalidState)?;
        instruction::wait_for_interrupt();
        Ok(())
    })
}

/// Consumes a local start or park event.
pub(crate) fn take_local_event(irq: &irq::LocalIrqDisabled) -> HartEvent {
    let state = state::current();
    loop {
        match state.wait() {
            HartState::StartPending => {
                if let Ok(stage) = state.try_start(irq) {
                    return HartEvent::Start(stage);
                }
            }
            HartState::Stopped => return HartEvent::Park,
            _ => return HartEvent::None,
        }
    }
}

/// Returns whether the hart can receive ordinary firmware IPIs.
#[inline]
pub fn can_receive_ipi(hart: HartId) -> bool {
    matches!(status(hart), HartState::Started | HartState::Suspended)
}

/// Runs Runtime's `prepare` callback before discarding the current stack.
///
/// For non-retentive suspend, it records `prepare_resume` and `resume_addr`.
/// Warmboot runs `prepare_resume` before entering S-mode at `resume_addr`.
fn enter_warmboot(prepare: impl FnOnce(&irq::LocalIrqDisabled) -> Result<()>) -> Result<!> {
    irq::with_local_disabled(|irq| {
        if !crate::recovery::is_ready() {
            return Err(Error::NotReady);
        }
        prepare(irq)?;
        // SAFETY: Runtime recovery is ready, MIE is masked, and preparation has returned.
        unsafe { warmboot() }
    })
}

/// Selects the current hart's next action in warmboot.
pub(crate) fn warmboot_action(irq: &irq::LocalIrqDisabled) -> WarmbootAction<'_> {
    let (hart, state) = state::current_with_id();
    let Ok((stage, prepare)) = state.try_resume(irq) else {
        return WarmbootAction::WaitForStart(hart);
    };
    prepare();
    WarmbootAction::Resume {
        stage,
        hart,
        _irq: irq,
    }
}

#[must_use = "call complete after staging the return CSRs"]
pub(crate) enum WarmbootAction<'a> {
    Resume {
        stage: NextStage,
        hart: HartId,
        _irq: &'a irq::LocalIrqDisabled,
    },
    WaitForStart(HartId),
}

impl<'irq> WarmbootAction<'irq> {
    /// Completes a pending resume after preparing the return CSRs and returns the hart ID.
    pub(crate) fn complete(self, _ready: StageContextReady<'irq>) -> HartId {
        match self {
            Self::Resume { hart, .. } => {
                state::of(hart)
                    .complete_nonretentive_resume()
                    .expect("resume completed outside RESUME_PENDING");
                hart
            }
            Self::WaitForStart(hart) => hart,
        }
    }
}

fn prepare_suspend(irq: &irq::LocalIrqDisabled) -> Result<()> {
    let ipi = ipi::get().ok_or(Error::NotSupported)?;
    ipi.acknowledge(irq)?;
    ipi.process_pending(irq);
    ipi.enable_interrupt(irq);
    Ok(())
}
