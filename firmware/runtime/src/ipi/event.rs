//! Registration and dispatch of firmware IPI events.

use core::sync::atomic::{
    AtomicUsize,
    Ordering::{Acquire, Release},
};

use super::{Device, Ipi};
use crate::{
    Result,
    hart::{HartId, PerHart},
    instruction::fence_all,
    irq::DisabledLocalIrqGuard,
    sync::Once,
};

/// An event that can be sent through the firmware IPI service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum IpiEvent {
    /// A request for a supervisor software interrupt.
    Supervisor,
    /// A request to process the firmware's remote-fence queue.
    Rfence,
}

pub(super) const EVENT_COUNT: usize = 2;
// Process firmware work before requesting a supervisor interrupt.
const PROCESS_ORDER: [IpiEvent; EVENT_COUNT] = [IpiEvent::Rfence, IpiEvent::Supervisor];
const _: () = assert!(EVENT_COUNT <= usize::BITS as usize);

impl IpiEvent {
    fn mask(self) -> usize {
        1usize << self as usize
    }
}

impl Ipi {
    pub(super) fn new(device: Device) -> Self {
        Self {
            device,
            pending: PerHart::new(|_| AtomicUsize::new(0)),
            handlers: [const { Once::new() }; EVENT_COUNT],
        }
    }

    pub(super) fn register_handler(&self, event: IpiEvent, handler: fn(HartId)) -> Result<()> {
        self.handlers[event as usize].init(handler).map(|_| ())
    }

    pub(super) fn handler(&self, event: IpiEvent) -> Option<fn(HartId)> {
        self.handlers[event as usize].get().copied()
    }

    /// Marks `event` as pending on `hart`.
    ///
    /// Returns `true` if no events were pending, or `false` if any event was already pending.
    /// The caller sends a hardware IPI to `hart` only if this method returns `true`.
    pub(super) fn post(&self, hart: HartId, event: IpiEvent) -> bool {
        self.pending.get(hart).fetch_or(event.mask(), Release) == 0
    }

    pub(crate) fn process_pending(&self, _irq: &DisabledLocalIrqGuard) {
        fence_all();
        let hart = HartId::current();
        let pending = self.pending.get(hart).swap(0, Acquire);
        for event in PROCESS_ORDER {
            if pending & event.mask() != 0 {
                let handler = self
                    .handler(event)
                    .expect("BUG: pending IPI event has no registered handler");
                handler(hart);
            }
        }
    }
}
