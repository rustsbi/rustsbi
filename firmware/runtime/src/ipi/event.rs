//! Registration and dispatch of firmware IPI events.

use core::sync::atomic::{
    AtomicUsize,
    Ordering::{Acquire, Release},
};

use super::{Device, Ipi};
use crate::{
    Error, Result,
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
            pending: PerHart::new(|_| AtomicUsize::new(0))
                .expect("BUG: topology must be published before Ipi::new"),
            handlers: [const { Once::new() }; EVENT_COUNT],
        }
    }

    /// Registers a permanent handler for a firmware IPI event.
    ///
    /// Runtime invokes the handler on the target hart in M-mode with local
    /// machine interrupts disabled.
    pub fn register(&self, event: IpiEvent, handler: fn(HartId)) -> Result<()> {
        let mut registered = false;
        self.handlers[event as usize].call_once(|| {
            registered = true;
            handler
        });
        registered.then_some(()).ok_or(Error::AlreadyInitialized)
    }

    pub(super) fn handler(&self, event: IpiEvent) -> Option<fn(HartId)> {
        self.handlers[event as usize].get().copied()
    }

    pub(super) fn post(&self, hart: HartId, event: IpiEvent) {
        self.pending.get(hart).fetch_or(event.mask(), Release);
    }

    pub(crate) fn process_pending(&self, _irq: &DisabledLocalIrqGuard) {
        fence_all();
        let hart = HartId::current().expect("BUG: current hart not in topology");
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
