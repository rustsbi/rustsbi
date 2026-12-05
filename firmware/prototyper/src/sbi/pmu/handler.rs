//! PMU overflow interrupt handling on the current hart.

use runtime::{hart::HartId, sse::EventContext};

use super::state;

/// Delivery modes for a hart's PMU overflow interrupt.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(in crate::sbi) enum PmuHandler {
    /// Use ordinary hardware interrupt delivery to supervisor mode where supported.
    #[default]
    SupervisorTrap,
    /// Deliver overflows as supervisor software events from Runtime.
    Sse,
}

/// Reports whether the current hart supports PMU overflow delivery via SSE.
pub(in crate::sbi) fn supports_sse_overflow(hart: HartId) -> bool {
    state(hart).lock().sse_overflow_supported.unwrap_or(false)
}

/// Selects the current hart's PMU overflow handler and masks the interrupt when switching.
pub(in crate::sbi) fn set_overflow_handler(context: &EventContext<'_>, handler: PmuHandler) {
    let mut state = state(context.hart()).lock();
    if state.overflow_handler == handler {
        return;
    }
    context.set_pmu_overflow_delegated(handler == PmuHandler::SupervisorTrap);
    state.overflow_handler = handler;
}

/// Masks and acknowledges a PMU overflow interrupt handled through SSE.
pub(in crate::sbi) fn acknowledge_sse_overflow(context: &EventContext<'_>) -> bool {
    if !state(context.hart()).lock().uses_sse_overflow_handler() {
        return false;
    }
    context.disable_pmu();
    true
}
