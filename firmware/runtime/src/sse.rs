//! Runtime hooks connecting supervisor software events (SSE) to trap and lifecycle paths.

use core::{
    cell::Cell,
    sync::atomic::{AtomicBool, Ordering},
};

use crate::{
    Error, Result,
    hart::{HartId, hart_local},
    irq::{self, DisabledLocalIrqGuard},
    sync::Once,
};

/// Supervisor state saved when Runtime enters an SSE event handler.
#[derive(Clone, Copy, Default)]
pub struct Interrupted {
    /// The previous `sepc` value.
    pub sepc: usize,
    /// The saved status bits in SSE interrupted-flag layout.
    pub flags: usize,
    /// The saved `a6` register.
    pub a6: usize,
    /// The saved `a7` register.
    pub a7: usize,
}

/// Firmware SSE event policy called by Runtime with local interrupts disabled.
pub trait EventCallbacks: Sync {
    /// Saves `capture()` for the next runnable event and returns its entry PC and argument.
    fn take_pending(
        &self,
        irq: &DisabledLocalIrqGuard,
        capture: &mut dyn FnMut() -> Interrupted,
    ) -> Option<(usize, usize)>;

    /// Handles a local PMU overflow interrupt if SSE owns its route.
    fn pmu_overflow(&self, irq: &DisabledLocalIrqGuard) -> bool;

    /// Queues an S/HS double trap if its handler can run immediately.
    fn queue_double_trap(&self, irq: &DisabledLocalIrqGuard) -> bool;

    /// Discards events associated with the stopping hart's supervisor context.
    fn hart_stopping(&self, hart: HartId, irq: &DisabledLocalIrqGuard);
}

hart_local! {
    static READY: AtomicBool = AtomicBool::new(false);
    static STAGED_COMPLETION: Cell<Option<Interrupted>> = Cell::new(None);
}

static CALLBACKS: Once<&'static dyn EventCallbacks> = Once::new();

/// Installs SSE event callbacks once during firmware initialization.
pub fn install(callbacks: &'static dyn EventCallbacks) -> Result<()> {
    let mut installed = false;
    CALLBACKS.call_once(|| {
        installed = true;
        callbacks
    });
    installed.then_some(()).ok_or(Error::AlreadyInitialized)
}

/// Publishes whether an event is ready to run on `hart`.
#[inline]
pub fn set_ready(hart: HartId, ready: bool) {
    READY.get(hart).store(ready, Ordering::Release);
}

/// Stages an interrupted supervisor context to be restored upon ecall return.
#[inline]
pub fn stage_completion(interrupted: Interrupted) {
    let irq = irq::disable_local();
    STAGED_COMPLETION.get_with(&irq).set(Some(interrupted));
}

#[inline]
pub(crate) fn take_staged_completion(irq: &DisabledLocalIrqGuard) -> Option<Interrupted> {
    STAGED_COMPLETION.get_with(irq).take()
}

pub(crate) fn take_pending(
    irq: &DisabledLocalIrqGuard,
    mut capture: impl FnMut() -> Interrupted,
) -> Option<(HartId, usize, usize)> {
    if !READY.current().load(Ordering::Acquire) {
        return None;
    }
    let callbacks = *CALLBACKS.get()?;
    let (pc, arg) = callbacks.take_pending(irq, &mut capture)?;
    Some((HartId::current().expect("BUG: current hart not in topology"), pc, arg))
}

pub(crate) fn pmu_overflow(irq: &DisabledLocalIrqGuard) -> bool {
    CALLBACKS
        .get()
        .is_some_and(|callbacks| callbacks.pmu_overflow(irq))
}

pub(crate) fn queue_double_trap(irq: &DisabledLocalIrqGuard) -> bool {
    CALLBACKS
        .get()
        .is_some_and(|callbacks| callbacks.queue_double_trap(irq))
}

pub(crate) fn hart_stopping(hart: HartId, irq: &DisabledLocalIrqGuard) {
    if let Some(&callbacks) = CALLBACKS.get() {
        callbacks.hart_stopping(hart, irq);
    }
}
