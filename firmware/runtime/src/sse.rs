//! Callbacks connecting supervisor events to Runtime's trap and IPI paths.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use spin::Once;

use crate::{
    Error, Result,
    hart::{self, HartId, PerHart},
    ipi::Ipi,
    irq::{self, LocalIrqDisabled},
};

mod hardware;
use hardware::Features;

/// Supervisor state saved when Runtime enters an event handler.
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

/// Access to event-delivery hardware while local interrupts are disabled.
///
/// The borrowed interrupt guard ties this context to the current hart and exclusion scope.
pub struct EventContext<'a> {
    hart: HartId,
    _irq: &'a LocalIrqDisabled,
}

impl EventContext<'_> {
    /// Returns the hart that owns this context.
    pub fn hart(&self) -> HartId {
        self.hart
    }

    /// Wakes a remote hart so Runtime can check it for SSE events.
    pub fn signal(&self, ipi: &Ipi, target: HartId) -> Result<()> {
        if self.hart != target {
            ipi.send_hardware_ipi(target).map_err(|_| Error::IoError)?;
        }
        Ok(())
    }
}

/// Runs an event operation on the current hart with local interrupts disabled.
pub fn with_local<T>(f: impl FnOnce(&EventContext<'_>) -> T) -> T {
    irq::with_local_disabled(|irq| {
        f(&EventContext {
            hart: hart::current_hart(),
            _irq: irq,
        })
    })
}

/// Firmware event policy called by Runtime with local interrupts disabled.
pub trait EventCallbacks: Sync {
    /// Saves `capture()` for the next runnable event and returns its entry PC and argument.
    fn take_pending(
        &self,
        context: &EventContext<'_>,
        capture: &mut dyn FnMut() -> Interrupted,
    ) -> Option<(usize, usize)>;

    /// Completes the current event and returns the interrupted supervisor state.
    fn complete_current(&self, context: &EventContext<'_>) -> Option<Interrupted>;

    /// Handles the local PMU overflow if SSE owns its interrupt route.
    fn pmu_overflow(&self, context: &EventContext<'_>) -> bool;

    /// Queues an S/HS double trap if its handler can run immediately.
    fn queue_double_trap(&self, context: &EventContext<'_>) -> bool;

    /// Discards events associated with the stopping hart's supervisor context.
    fn hart_stopping(&self, context: &EventContext<'_>);
}

struct Registration {
    callbacks: &'static dyn EventCallbacks,
    harts: PerHart<HartEvents>,
    ready_count: AtomicUsize,
}

#[derive(Default)]
struct HartEvents {
    ready: AtomicBool,
    completion_requested: AtomicBool,
    features: Once<Features>,
}

static CALLBACKS: Once<Registration> = Once::new();

/// Installs event callbacks and delivery state once during firmware initialization.
pub fn install(callbacks: &'static dyn EventCallbacks) -> Result<()> {
    let mut installed = false;
    CALLBACKS.try_call_once(|| {
        let harts = PerHart::new(|_| HartEvents::default())?;
        installed = true;
        Ok::<_, Error>(Registration {
            callbacks,
            harts,
            ready_count: AtomicUsize::new(0),
        })
    })?;
    installed.then_some(()).ok_or(Error::AlreadyInitialized)
}

/// Probes local SSE hardware capabilities once after Runtime recovery is ready.
pub fn init_current() {
    if let Some(registration) = CALLBACKS.get() {
        registration
            .harts
            .get(hart::current_hart())
            .features
            .call_once(Features::detect);
    }
}

/// Publishes whether an event is ready to run on the given hart.
///
/// The event policy serializes updates for each hart.
pub fn set_ready(hart: HartId, ready: bool) {
    if let Some(registration) = CALLBACKS.get() {
        let flag = &registration.harts.get(hart).ready;
        if flag.load(Ordering::Relaxed) != ready {
            flag.store(ready, Ordering::Release);
            if ready {
                registration.ready_count.fetch_add(1, Ordering::Release);
            } else {
                registration.ready_count.fetch_sub(1, Ordering::Release);
            }
        }
    }
}

#[inline]
pub(crate) fn has_ready_harts() -> bool {
    CALLBACKS
        .get()
        .is_some_and(|registration| registration.ready_count.load(Ordering::Acquire) != 0)
}

fn features(hart: HartId) -> Features {
    CALLBACKS
        .get()
        .and_then(|registration| registration.harts.get(hart).features.get())
        .copied()
        .unwrap_or_default()
}

/// Reports whether the given hart supports supervisor double traps.
pub fn supports_double_trap(hart: HartId) -> bool {
    features(hart).double_trap
}

pub(crate) fn trap_features(hart: HartId) -> (bool, bool) {
    let features = features(hart);
    (
        features.landing_pad,
        features.double_trap && hardware::double_trap_enabled(),
    )
}

pub(crate) fn take_pending(
    mut capture: impl FnMut() -> Interrupted,
) -> Option<(HartId, usize, usize)> {
    let registration = CALLBACKS.get()?;
    let hart = hart::current_hart();
    if !registration.harts.get(hart).ready.load(Ordering::Acquire) {
        return None;
    }
    irq::with_local_disabled(|irq| {
        let context = EventContext { hart, _irq: irq };
        let (pc, arg) = registration
            .callbacks
            .take_pending(&context, &mut capture)?;
        Some((hart, pc, arg))
    })
}

/// Requests completion of a running event when the current SSE completion call returns.
pub fn request_completion() {
    if let Some(registration) = CALLBACKS.get() {
        with_local(|context| {
            registration
                .harts
                .get(context.hart())
                .completion_requested
                .store(true, Ordering::Relaxed);
        });
    }
}

pub(crate) fn take_completion_request() -> bool {
    CALLBACKS.get().is_some_and(|registration| {
        with_local(|context| {
            registration
                .harts
                .get(context.hart())
                .completion_requested
                .swap(false, Ordering::Relaxed)
        })
    })
}

pub(crate) fn complete_current() -> Option<(HartId, Interrupted)> {
    let callbacks = CALLBACKS.get()?.callbacks;
    with_local(|context| Some((context.hart(), callbacks.complete_current(context)?)))
}

pub(crate) fn pmu_overflow() -> bool {
    CALLBACKS.get().is_some_and(|registration| {
        with_local(|context| registration.callbacks.pmu_overflow(context))
    })
}

pub(crate) fn queue_double_trap() -> bool {
    CALLBACKS.get().is_some_and(|registration| {
        with_local(|context| registration.callbacks.queue_double_trap(context))
    })
}

pub(crate) fn hart_stopping(hart: HartId, irq: &LocalIrqDisabled) {
    if let Some(registration) = CALLBACKS.get() {
        registration
            .callbacks
            .hart_stopping(&EventContext { hart, _irq: irq });
    }
}
