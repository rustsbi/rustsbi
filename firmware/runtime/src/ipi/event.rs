//! Registration and dispatch of firmware IPI events.

use core::sync::atomic::{
    AtomicUsize,
    Ordering::{Acquire, Release},
};

use super::{Device, Ipi};
use crate::{
    Result,
    hart::{HartId, PerHart, fence},
    instruction::fence_all,
    irq::DisabledLocalIrqGuard,
    sync::Once,
};

/// An event that can be sent through the firmware IPI service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum IpiEvent {
    /// A request for a supervisor software interrupt.
    Supervisor = 0,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub(super) enum InternalEvent {
    Supervisor = 0,
    Rfence = 1,
}

impl From<IpiEvent> for InternalEvent {
    #[inline]
    fn from(event: IpiEvent) -> Self {
        match event {
            IpiEvent::Supervisor => Self::Supervisor,
        }
    }
}

pub(super) const EXTERNAL_EVENT_COUNT: usize = 1;
const EVENT_COUNT: usize = 2;
// Process firmware work before requesting a supervisor interrupt.
const PROCESS_ORDER: [InternalEvent; EVENT_COUNT] =
    [InternalEvent::Rfence, InternalEvent::Supervisor];
const _: () = assert!((IpiEvent::Supervisor as usize) < EXTERNAL_EVENT_COUNT);
const _: () = assert!(EVENT_COUNT <= usize::BITS as usize);

impl InternalEvent {
    fn mask(self) -> usize {
        1usize << self as usize
    }
}

impl Ipi {
    pub(super) fn new(device: Device) -> Self {
        Self {
            device,
            pending: PerHart::new(|_| AtomicUsize::new(0)),
            handlers: [const { Once::new() }; EXTERNAL_EVENT_COUNT],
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
    pub(super) fn post(&self, hart: HartId, event: InternalEvent) -> bool {
        self.pending.get(hart).fetch_or(event.mask(), Release) == 0
    }

    pub(crate) fn process_pending(&self, irq: &DisabledLocalIrqGuard) {
        fence_all();
        let hart = HartId::current();
        let pending = self.pending.get(hart).swap(0, Acquire);
        for event in PROCESS_ORDER {
            if pending & event.mask() != 0 {
                match event {
                    InternalEvent::Rfence => fence::handle_ipi(hart, irq),
                    InternalEvent::Supervisor => {
                        let handler = self
                            .handler(IpiEvent::Supervisor)
                            .expect("BUG: pending IPI event has no registered handler");
                        handler(hart);
                    }
                }
            }
        }
    }
}
