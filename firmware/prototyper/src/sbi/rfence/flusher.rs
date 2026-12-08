//! Multi-hart remote fence coordinator and completion tracking over firmware IPIs.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use runtime::{
    Error, Result,
    hart::{HartId, PerHart, fence::FenceOp},
    ipi::{Ipi, IpiEvent},
    sync::{Once, SpinLock},
};

use crate::sbi::pmu;

/// Capacity of each hart's inline incoming fence queue.
const QUEUE_CAPACITY: usize = 16;

#[derive(Clone, Copy)]
struct FenceRequest {
    op: FenceOp,
    requester: HartId,
}

#[repr(align(128))]
struct CacheAligned<T>(T);

/// Fixed-capacity ring buffer storing pending remote fences for one hart.
struct FenceQueue {
    slots: [Option<FenceRequest>; QUEUE_CAPACITY],
    head: usize,
    len: usize,
}

impl FenceQueue {
    const fn new() -> Self {
        Self {
            slots: [None; QUEUE_CAPACITY],
            head: 0,
            len: 0,
        }
    }

    fn push(&mut self, request: FenceRequest) -> bool {
        if self.len >= QUEUE_CAPACITY {
            return false;
        }
        let tail = (self.head + self.len) % QUEUE_CAPACITY;
        self.slots[tail] = Some(request);
        self.len += 1;
        true
    }

    fn pop(&mut self) -> Option<FenceRequest> {
        if self.len == 0 {
            return None;
        }
        let request = self.slots[self.head].take();
        self.head = (self.head + 1) % QUEUE_CAPACITY;
        self.len -= 1;
        request
    }

    /// Removes the oldest pending request originating from `requester`, if still queued.
    fn cancel_from(&mut self, requester: HartId) -> bool {
        for offset in 0..self.len {
            let index = (self.head + offset) % QUEUE_CAPACITY;
            if self.slots[index].is_some_and(|req| req.requester == requester) {
                for shift in offset..self.len - 1 {
                    let dst = (self.head + shift) % QUEUE_CAPACITY;
                    let src = (self.head + shift + 1) % QUEUE_CAPACITY;
                    self.slots[dst] = self.slots[src].take();
                }
                self.slots[(self.head + self.len - 1) % QUEUE_CAPACITY] = None;
                self.len -= 1;
                return true;
            }
        }
        false
    }
}

/// Outgoing remote completion counter for one hart, isolated from incoming queue traffic.
struct PendingBatch {
    remaining: AtomicU32,
    failed: AtomicBool,
}

impl PendingBatch {
    const fn new() -> Self {
        Self {
            remaining: AtomicU32::new(0),
            failed: AtomicBool::new(false),
        }
    }

    fn begin(&self) -> bool {
        if !self.is_done() {
            return false;
        }
        self.failed.store(false, Ordering::Relaxed);
        true
    }

    fn add_target(&self) {
        self.remaining.fetch_add(1, Ordering::Relaxed);
    }

    fn complete_target(&self, success: bool) {
        if !success {
            self.failed.store(true, Ordering::Relaxed);
        }
        // Pairs with the Acquire fence in `is_done` so the requester observes
        // every target's completion status once `remaining` reaches zero.
        self.remaining.fetch_sub(1, Ordering::Release);
    }

    fn is_done(&self) -> bool {
        if self.remaining.load(Ordering::Relaxed) != 0 {
            return false;
        }
        core::sync::atomic::fence(Ordering::Acquire);
        true
    }

    fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

struct HartMailbox {
    incoming: CacheAligned<SpinLock<FenceQueue>>,
    outgoing: CacheAligned<PendingBatch>,
}

impl HartMailbox {
    const fn new() -> Self {
        Self {
            incoming: CacheAligned(SpinLock::new(FenceQueue::new())),
            outgoing: CacheAligned(PendingBatch::new()),
        }
    }
}

/// Multi-hart remote fence coordinator backed by per-hart mailboxes and firmware IPIs.
pub(super) struct FenceFlusher {
    ipi: &'static Ipi,
    mailboxes: PerHart<HartMailbox>,
}

static FLUSHER: Once<FenceFlusher> = Once::new();

impl FenceFlusher {
    /// Allocates per-hart mailboxes, registers the RFENCE IPI handler, and returns the service.
    pub(super) fn init(ipi: &'static Ipi) -> Result<&'static Self> {
        let mut initialized = false;
        let flusher = FLUSHER.try_call_once(|| -> Result<Self> {
            initialized = true;
            Ok(Self {
                ipi,
                mailboxes: PerHart::new(|_| HartMailbox::new())?,
            })
        })?;
        if !initialized {
            return Err(Error::AlreadyInitialized);
        }
        ipi.register(IpiEvent::Rfence, handle_ipi)?;
        Ok(flusher)
    }

    /// Executes `op` across `targets` and waits until every target has completed it.
    pub(super) fn flush(
        &self,
        requester: HartId,
        op: FenceOp,
        targets: impl Iterator<Item = HartId>,
    ) -> bool {
        let outgoing = &self.mailboxes.get(requester).outgoing.0;
        if !outgoing.begin() {
            return false;
        }
        let mut dispatch_failed = false;

        for target in targets {
            if target == requester {
                if execute_local(op).is_err() {
                    dispatch_failed = true;
                }
                continue;
            }
            if !self.dispatch_remote(requester, target, op) {
                dispatch_failed = true;
                break;
            }
        }

        // Always wait for targets already dispatched before reporting any error.
        while !outgoing.is_done() {
            self.run_one_pending(requester);
        }
        !dispatch_failed && !outgoing.has_failed()
    }

    fn dispatch_remote(&self, requester: HartId, target: HartId, op: FenceOp) -> bool {
        let outgoing = &self.mailboxes.get(requester).outgoing.0;
        let incoming = &self.mailboxes.get(target).incoming.0;
        outgoing.add_target();
        let request = FenceRequest { op, requester };
        loop {
            // Non-blocking lock lets the caller service its own incoming queue and
            // avoids circular deadlock when two harts flush each other concurrently.
            if let Some(mut queue) = incoming.try_lock()
                && queue.push(request)
            {
                break;
            }
            self.run_one_pending(requester);
        }
        if self.ipi.send(IpiEvent::Rfence, [target]).is_ok() {
            return true;
        }

        // If the target has not popped our request yet, retract it and account
        // for the failure here; otherwise the target will still acknowledge it.
        let cancelled = loop {
            if let Some(mut queue) = incoming.try_lock() {
                break queue.cancel_from(requester);
            }
            self.run_one_pending(requester);
        };
        if cancelled {
            outgoing.complete_target(false);
        }
        false
    }

    fn run_one_pending(&self, hart: HartId) -> bool {
        let Some(request) = self.mailboxes.get(hart).incoming.0.lock().pop() else {
            return false;
        };
        let success = execute_local(request.op).is_ok();
        self.mailboxes
            .get(request.requester)
            .outgoing
            .0
            .complete_target(success);
        true
    }
}

fn handle_ipi(hart: HartId) {
    let Some(flusher) = FLUSHER.get() else {
        return;
    };
    while flusher.run_one_pending(hart) {}
}

fn execute_local(op: FenceOp) -> Result<()> {
    op.execute()?;
    pmu::record(super::received_event(op));
    Ok(())
}
