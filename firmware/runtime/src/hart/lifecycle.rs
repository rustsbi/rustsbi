//! Hart start, stop, and suspend state transitions.

use crate::boot::finish_boot;
use crate::{Error, Result, instruction, ipi, irq};
use alloc::boxed::Box;
use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU8, Ordering};
use csr::standard::isa::values::status::Privilege;

use super::HartId;
use crate::boot::NextStage;
use spin::Once;

// State values are private Runtime facts, not SBI state IDs.
const STATE_STARTED: u8 = 0;
const STATE_STOPPED: u8 = 1;
const STATE_START_PENDING: u8 = 2;
const STATE_SUSPENDED: u8 = 4;
const STATE_RESUME_PENDING: u8 = 6;
const STATE_STARTING: u8 = u8::MAX;

#[repr(align(128))]
struct HartStateCell {
    state: AtomicU8,
    stage: UnsafeCell<Option<NextStage>>,
    transfer: UnsafeCell<Option<ControlTransfer>>,
}

impl HartStateCell {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(STATE_STOPPED),
            stage: UnsafeCell::new(None),
            transfer: UnsafeCell::new(None),
        }
    }

    /// # Safety
    /// The caller must own this hart's current ecall return path.
    unsafe fn set_transfer(&self, transfer: ControlTransfer) {
        // SAFETY: The owning hart is the only accessor of its pending transfer.
        let pending = unsafe { &mut *self.transfer.get() };
        debug_assert!(pending.is_none());
        *pending = Some(transfer);
    }
}

// SAFETY:
// 1. State publication is atomic.
// 2. The next stage is written under a private reservation and consumed by the owning hart.
// 3. Only the owning hart accesses its pending ecall control transfer.
unsafe impl Sync for HartStateCell {}

static HART_STATES: Once<Box<[HartStateCell]>> = Once::new();

/// Protocol-independent hart lifecycle state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HartState {
    /// The hart is executing normally.
    Started,
    /// The hart is parked outside lower privilege modes.
    Stopped,
    /// A start handoff is being published or is waiting for the hart.
    StartPending,
    /// The hart is in a retentive platform suspend state.
    Suspended,
    /// A non-retentive resume is being prepared.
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

/// Result of reserving a stopped hart for a start request.
pub enum StartOutcome {
    /// The request owns the start handoff.
    Accepted,
    /// The hart was not stopped and could not be reserved.
    AlreadyRunning,
}

/// A control transfer requested by the current SBI call.
pub(crate) enum ControlTransfer {
    /// A lower-privilege stage entered from the ecall return path.
    NonRetentiveResume(NextStage),
    /// Complete the running supervisor software event, if any.
    CompleteSse,
}

pub(crate) fn request_sse_completion() {
    irq::with_local_disabled(|_| {
        // SAFETY: The current ecall owns this hart's return path.
        unsafe { cell(current_hart()).set_transfer(ControlTransfer::CompleteSse) };
    });
}

/// Stages the initial boot handoff for the current hart.
///
/// # Safety
///
/// Run on the boot hart before its initial handoff. The boot loader must
/// authorize execution at `start_addr` in `next_mode`.
/// An M-mode payload must uphold the firmware's live Rust memory invariants.
pub unsafe fn stage_boot_handoff(
    next_mode: Privilege,
    start_addr: usize,
    opaque: usize,
) -> Result<()> {
    let hart = current_hart();
    let cell = cell(hart);
    if cell
        .state
        .compare_exchange(
            STATE_STOPPED,
            STATE_STARTING,
            Ordering::Acquire,
            Ordering::Relaxed,
        )
        .is_err()
    {
        return Err(Error::Busy);
    }
    // SAFETY: STARTING reserves the slot for this hart's boot path.
    unsafe {
        *cell.stage.get() = Some(NextStage {
            start_addr,
            opaque,
            next_mode,
        })
    };
    cell.state.store(STATE_START_PENDING, Ordering::Release);
    Ok(())
}

/// Requests that a stopped hart enter S-mode with its hart ID and `opaque` in a0 and a1.
///
/// [`StartOutcome::Accepted`] means the entry has been published.
/// The target hart may still be waiting to consume it.
pub fn start(hart: HartId, start_addr: usize, opaque: usize) -> Result<StartOutcome> {
    let cell = cell(hart);
    if cell
        .state
        .compare_exchange(
            STATE_STOPPED,
            STATE_STARTING,
            Ordering::Acquire,
            Ordering::Relaxed,
        )
        .is_err()
    {
        return Ok(StartOutcome::AlreadyRunning);
    }
    if let Err(error) = super::wakeup::wake(hart) {
        cell.state.store(STATE_STOPPED, Ordering::Release);
        return Err(error);
    }
    // SAFETY: STARTING reserves the slot until the Release publication.
    unsafe { *cell.stage.get() = Some(NextStage::supervisor(start_addr, opaque)) };
    cell.state.store(STATE_START_PENDING, Ordering::Release);
    Ok(StartOutcome::Accepted)
}

/// Consumes a local start or park event.
pub(crate) fn take_local_event() -> HartEvent {
    let cell = cell(current_hart());
    loop {
        match cell.state.load(Ordering::Acquire) {
            STATE_START_PENDING => {
                if cell
                    .state
                    .compare_exchange(
                        STATE_START_PENDING,
                        STATE_STARTED,
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    )
                    .is_ok()
                {
                    // SAFETY:
                    // 1. The acquire-release transition consumes the published stage.
                    // 2. Only this hart consumes its local stage.
                    let stage = unsafe { (*cell.stage.get()).take() }
                        .expect("BUG: start state without staged handoff");
                    return HartEvent::Start(stage);
                }
            }
            STATE_STARTING => spin_loop(),
            STATE_STOPPED => return HartEvent::Park,
            _ => return HartEvent::None,
        }
    }
}

/// Reads a hart's protocol-independent lifecycle state.
#[inline]
pub fn status(hart: HartId) -> HartState {
    match cell(hart).state.load(Ordering::Acquire) {
        STATE_STARTED => HartState::Started,
        STATE_STOPPED => HartState::Stopped,
        STATE_START_PENDING | STATE_STARTING => HartState::StartPending,
        STATE_SUSPENDED => HartState::Suspended,
        STATE_RESUME_PENDING => HartState::ResumePending,
        _ => unreachable!("BUG: invalid Runtime hart state"),
    }
}

/// Returns whether the hart can receive ordinary firmware IPIs.
#[inline]
pub fn can_receive_ipi(hart: HartId) -> bool {
    matches!(status(hart), HartState::Started | HartState::Suspended)
}

/// Stops the current hart.
///
/// Success discards its supervisor context and parks in M-mode until a new
/// start request arrives, including across spurious WFI wakeups.
/// Only failures return to the caller.
/// Returns [`Error::IoError`] if the firmware IPI device is unavailable.
pub fn stop_current() -> Result<core::convert::Infallible> {
    irq::with_local_disabled(|irq| {
        let ipi = ipi::get().ok_or(Error::IoError)?;
        ipi.acknowledge(irq)?;
        ipi.enable_interrupt(irq);
        let hart = current_hart();
        crate::sse::hart_stopping(hart, irq);
        cell(hart).state.store(STATE_STOPPED, Ordering::Release);
        // SAFETY:
        // 1. This scope keeps machine interrupts disabled until the handoff.
        // 2. Stop retires the current call chain before reusing the hart stack.
        unsafe {
            core::arch::asm!(
                "tail {finish}",
                finish = sym finish_boot,
                options(noreturn)
            )
        }
    })
}

/// Enters the platform suspend wait for the current hart.
///
/// Returns [`Error::IoError`] if the firmware IPI device is unavailable.
pub fn suspend_current() -> Result<()> {
    irq::with_local_disabled(|irq| -> Result<()> {
        let ipi = ipi::get().ok_or(Error::IoError)?;
        ipi.acknowledge(irq)?;
        ipi.process_pending(irq);
        ipi.enable_interrupt(irq);
        Ok(())
    })?;
    cell(current_hart())
        .state
        .store(STATE_SUSPENDED, Ordering::Release);
    instruction::wait_for_interrupt();
    Ok(())
}

/// Completes a retentive resume on the current hart.
pub fn resume_current_retentive() -> Result<()> {
    let cell = cell(current_hart());
    if cell
        .state
        .compare_exchange(
            STATE_SUSPENDED,
            STATE_STARTED,
            Ordering::AcqRel,
            Ordering::Relaxed,
        )
        .is_err()
    {
        return Err(Error::InvalidState);
    }
    Ok(())
}

/// Reserves an S-mode resume at `resume_addr` with the hart ID and `opaque` in a0 and a1.
pub fn begin_nonretentive_resume(resume_addr: usize, opaque: usize) -> Result<ResumeTicket> {
    let cell = cell(current_hart());
    if cell
        .state
        .compare_exchange(
            STATE_SUSPENDED,
            STATE_RESUME_PENDING,
            Ordering::AcqRel,
            Ordering::Relaxed,
        )
        .is_err()
    {
        return Err(Error::InvalidState);
    }
    Ok(ResumeTicket {
        cell,
        stage: NextStage::supervisor(resume_addr, opaque),
        committed: false,
        _local: core::marker::PhantomData,
    })
}

/// A non-retentive resume reservation.
pub struct ResumeTicket {
    cell: &'static HartStateCell,
    stage: NextStage,
    committed: bool,
    // A reservation must be completed or dropped on the hart that created it.
    _local: core::marker::PhantomData<*mut ()>,
}

impl ResumeTicket {
    /// Publishes the resume entry for this hart's return from the suspend ecall.
    pub fn commit(mut self) {
        // SAFETY: The ticket owns the current hart's return path while resume is pending.
        unsafe {
            self.cell
                .set_transfer(ControlTransfer::NonRetentiveResume(self.stage))
        };
        self.cell.state.store(STATE_STARTED, Ordering::Release);
        self.committed = true;
    }
}

impl Drop for ResumeTicket {
    fn drop(&mut self) {
        if !self.committed {
            self.cell.state.store(STATE_SUSPENDED, Ordering::Release);
        }
    }
}

/// Takes the one-shot machine control transfer marker for the dispatch hart.
pub(crate) fn take_control_transfer(hart: HartId) -> Option<ControlTransfer> {
    assert_eq!(hart, current_hart());
    // SAFETY: The identity belongs to the calling hart, which consumes only
    // its own marker in the M-mode ecall return path.
    unsafe { (*cell(hart).transfer.get()).take() }
}

#[inline]
fn cell(hart: HartId) -> &'static HartStateCell {
    &HART_STATES.call_once(|| HartId::all().map(|_| HartStateCell::new()).collect())[hart.index()]
}

#[inline]
pub(crate) fn current_hart() -> HartId {
    HartId::current().expect("BUG: current hart is not in the boot topology")
}
