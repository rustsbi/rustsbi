//! Per-hart lifecycle state and staged handoff storage.

use super::{HartId, HartState, StartError, current_hart};
use crate::boot::NextStage;
use crate::irq::LocalIrqDisabled;
use alloc::boxed::Box;
use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::marker::PhantomData;
use core::ops::Deref;
use core::sync::atomic::{AtomicU8, Ordering};
use spin::Once;

// Private Runtime encodings.
const INTERNAL_STATE_STARTED: u8 = 0;
const INTERNAL_STATE_STOPPED: u8 = 1;
const INTERNAL_STATE_START_PENDING: u8 = 2;
const INTERNAL_STATE_SUSPENDED_RETENTIVE: u8 = 4;
const INTERNAL_STATE_RESUME_PENDING: u8 = 6;
const INTERNAL_STATE_SUSPENDED_NONRETENTIVE: u8 = 7;
// This start claimed state is different from the SBI standard,
// because hart start may fail when vendor defined hardware `wakeup::wake` fails.
// In this case the start request should be reverted before it converts
// into `INTERNAL_STATE_START_PENDING`.
const INTERNAL_STATE_START_CLAIMED: u8 = u8::MAX;

#[repr(align(128))]
pub(super) struct HartStateCell {
    state: AtomicU8,
    handoff: UnsafeCell<Option<Handoff>>,
}

enum Handoff {
    Start(NextStage),
    Resume { stage: NextStage, prepare: fn() },
}

impl HartStateCell {
    /// Claims the vacant start handoff entry for a stopped hart.
    ///
    /// # Errors
    ///
    /// Returns [`StartError::AlreadyStarted`] if the hart is started, or
    /// [`StartError::InvalidState`] for any other non-stopped state.
    #[inline]
    pub(super) fn try_claim_start(&self) -> Result<VacantHandoffEntry<'_>, StartError> {
        self.try_mark_start_claimed()
            .map_err(|state| match state {
                INTERNAL_STATE_STARTED => StartError::AlreadyStarted,
                _ => StartError::InvalidState,
            })?;
        Ok(VacantHandoffEntry { cell: self })
    }

    /// Marks the hart as started and returns its execution target.
    ///
    /// # Safety
    ///
    /// Call on the owning hart with local machine interrupts masked.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` if the state is not `START_PENDING`.
    #[inline]
    pub(super) unsafe fn try_start(&self) -> Result<NextStage, ()> {
        self.try_mark_started()?;
        // SAFETY: The CAS acquired the published handoff for its sole reader.
        let Some(Handoff::Start(stage)) = (unsafe { (*self.handoff.get()).take() }) else {
            unreachable!("start state without staged start handoff");
        };
        Ok(stage)
    }

    /// Completes a non-retentive resume after staging the return context.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` if the state is not `RESUME_PENDING`.
    #[inline]
    pub(super) fn complete_nonretentive_resume(&self) -> Result<(), ()> {
        self.mark_started(INTERNAL_STATE_RESUME_PENDING)
            .map(|_| ())
            .map_err(|_| ())
    }

    /// Returns the current state, reporting a claimed start as [`HartState::StartPending`].
    #[inline]
    pub(super) fn get(&self) -> HartState {
        decode_state(self.load_state())
    }

    /// Returns the current state, spinning until any claimed start is published or canceled.
    #[inline]
    pub(super) fn wait(&self) -> HartState {
        loop {
            match self.load_state() {
                INTERNAL_STATE_START_CLAIMED => spin_loop(),
                state => return decode_state(state),
            }
        }
    }

}

// Internal helpers.
impl HartStateCell {
    /// Creates a hart state cell representing an initialized stopped hart.
    #[inline]
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(INTERNAL_STATE_STOPPED),
            handoff: UnsafeCell::new(None),
        }
    }

    #[inline]
    fn load_state(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }

    #[inline]
    fn try_mark_start_claimed(&self) -> Result<u8, u8> {
        self.state.compare_exchange(
            INTERNAL_STATE_STOPPED,
            INTERNAL_STATE_START_CLAIMED,
            Ordering::Acquire,
            Ordering::Relaxed,
        )
    }

    /// Publishes the start handoff after the caller has written it.
    #[inline]
    fn mark_start_pending(&self) {
        self.state
            .store(INTERNAL_STATE_START_PENDING, Ordering::Release);
    }

    /// Marks a hart as started only if its start handoff is pending.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` if the state is not `START_PENDING`.
    #[inline]
    fn try_mark_started(&self) -> Result<u8, ()> {
        self.state
            .compare_exchange(
                INTERNAL_STATE_START_PENDING,
                INTERNAL_STATE_STARTED,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .map_err(|_| ())
    }

    #[inline]
    fn mark_started(&self, expected: u8) -> Result<u8, u8> {
        self.state.compare_exchange(
            expected,
            INTERNAL_STATE_STARTED,
            Ordering::Release,
            Ordering::Relaxed,
        )
    }

    #[inline]
    fn try_mark_resume_pending(&self) -> Result<u8, ()> {
        self.state
            .compare_exchange(
                INTERNAL_STATE_SUSPENDED_NONRETENTIVE,
                INTERNAL_STATE_RESUME_PENDING,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .map_err(|_| ())
    }
}

/// A value associated with the hart that created this handle.
pub(super) struct Current<T> {
    value: T,
    _local: PhantomData<*mut ()>,
}

impl<T: Deref> Deref for Current<T> {
    type Target = T::Target;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.value.deref()
    }
}

impl Current<&'static HartStateCell> {
    /// Marks the current hart stopped if it is started.
    #[inline]
    pub(super) fn try_mark_stopped(&self, _irq: &LocalIrqDisabled) -> Result<(), ()> {
        self.state
            .compare_exchange(
                INTERNAL_STATE_STARTED,
                INTERNAL_STATE_STOPPED,
                Ordering::Release,
                Ordering::Relaxed,
            )
            .map(|_| ())
            .map_err(|_| ())
    }

    /// Publishes retentive suspend and returns a handle to finish it.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` if the hart is not `STARTED`.
    #[inline]
    pub(super) fn try_suspend_retentive<'a>(
        &self,
        irq: &'a LocalIrqDisabled,
    ) -> Result<RetentiveSuspend<'a>, ()> {
        self.state
            .compare_exchange(
                INTERNAL_STATE_STARTED,
                INTERNAL_STATE_SUSPENDED_RETENTIVE,
                Ordering::Release,
                Ordering::Relaxed,
            )
            .map_err(|_| ())?;
        Ok(RetentiveSuspend {
            state: self.value,
            _irq: irq,
        })
    }

    /// Records the resume target and publishes non-retentive suspend.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` if the hart is not `STARTED`.
    #[inline]
    pub(super) fn try_suspend_nonretentive(
        &self,
        _irq: &LocalIrqDisabled,
        stage: NextStage,
        prepare: fn(),
    ) -> Result<(), ()> {
        if self.state.load(Ordering::Relaxed) != INTERNAL_STATE_STARTED {
            return Err(());
        }
        // SAFETY: This is the owning hart with local interrupts masked.
        // Remote start writers can claim only STOPPED, and this path calls no handlers.
        unsafe { *self.handoff.get() = Some(Handoff::Resume { stage, prepare }) };
        self.state
            .store(INTERNAL_STATE_SUSPENDED_NONRETENTIVE, Ordering::Release);
        Ok(())
    }

    /// Marks a non-retentive resume as pending and takes its handoff.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` if the hart is not in non-retentive suspend.
    #[inline]
    pub(super) fn try_resume(&self, _irq: &LocalIrqDisabled) -> Result<(NextStage, fn()), ()> {
        self.try_mark_resume_pending()?;
        // SAFETY: The CAS acquired the published handoff for the interrupt-masked owning hart.
        let Some(Handoff::Resume { stage, prepare }) = (unsafe { (*self.handoff.get()).take() })
        else {
            unreachable!("suspended hart without staged resume handoff");
        };
        Ok((stage, prepare))
    }
}

/// An in-progress retentive suspend within the local interrupt exclusion scope.
#[must_use = "call finish to mark the hart started again"]
pub(super) struct RetentiveSuspend<'a> {
    state: &'a HartStateCell,
    _irq: &'a LocalIrqDisabled,
}

impl RetentiveSuspend<'_> {
    /// Marks the hart started after it wakes.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` if the hart is no longer in retentive suspend.
    #[inline]
    pub(super) fn finish(self) -> Result<(), ()> {
        self.state
            .mark_started(INTERNAL_STATE_SUSPENDED_RETENTIVE)
            .map(|_| ())
            .map_err(|_| ())
    }
}

/// Exclusive access to a vacant handoff slot.
#[must_use = "use the entry to publish the handoff or cancel the start"]
pub(super) struct VacantHandoffEntry<'a> {
    cell: &'a HartStateCell,
}

impl VacantHandoffEntry<'_> {
    /// Consumes the entry, recording the next stage and marking the hart start-pending.
    #[inline]
    pub(super) fn insert(self, stage: NextStage) {
        // SAFETY: The successful start claim grants exclusive access to the slot.
        unsafe { *self.cell.handoff.get() = Some(Handoff::Start(stage)) };
        self.cell.mark_start_pending();
    }

    /// Restores the stopped state when the wake request fails.
    #[inline]
    pub(super) fn cancel_start(self) {
        self.cell.state.store(INTERNAL_STATE_STOPPED, Ordering::Release);
    }
}

// SAFETY: Lifecycle transitions publish the state atomically and synchronize
// handoff writes with consumption by the owning hart.
unsafe impl Sync for HartStateCell {}

static HART_STATES: Once<Box<[HartStateCell]>> = Once::new();

#[inline]
pub(super) fn of(hart: HartId) -> &'static HartStateCell {
    &HART_STATES.call_once(|| HartId::all().map(|_| HartStateCell::new()).collect())[hart.index()]
}

#[inline]
pub(super) fn current() -> Current<&'static HartStateCell> {
    current_with_id().1
}

#[inline]
pub(super) fn current_with_id() -> (HartId, Current<&'static HartStateCell>) {
    let hart = current_hart();
    let state = Current {
        value: of(hart),
        _local: PhantomData,
    };
    (hart, state)
}

#[inline]
fn decode_state(state: u8) -> HartState {
    match state {
        INTERNAL_STATE_STARTED => HartState::Started,
        INTERNAL_STATE_STOPPED => HartState::Stopped,
        INTERNAL_STATE_START_PENDING | INTERNAL_STATE_START_CLAIMED => HartState::StartPending,
        INTERNAL_STATE_SUSPENDED_RETENTIVE | INTERNAL_STATE_SUSPENDED_NONRETENTIVE => {
            HartState::Suspended
        }
        INTERNAL_STATE_RESUME_PENDING => HartState::ResumePending,
        _ => unreachable!("BUG: invalid Runtime hart state"),
    }
}
