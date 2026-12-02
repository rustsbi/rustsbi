//! Per-hart storage binding for the remote fence protocol.

#![forbid(unsafe_code)]

use runtime::{
    Result,
    fence::LocalFence,
    hart::{HartId, PerHart},
};
use spin::Once;

mod protocol;
use protocol::{CompletionBatch, CompletionTracker, RequestQueue};
pub use protocol::{Request, RequestId};

/// State for remote fence operations involving one hart.
pub(crate) struct RFenceCell {
    queue: AlignedRequestQueue,
    completions: AlignedCompletionTracker,
}

#[repr(align(128))]
struct AlignedRequestQueue(RequestQueue<LocalFence>);

// Keep completion updates separate from incoming queue updates for performance.
#[repr(align(128))]
struct AlignedCompletionTracker(CompletionTracker);

impl RFenceCell {
    fn new() -> Self {
        Self {
            queue: AlignedRequestQueue(RequestQueue::new()),
            completions: AlignedCompletionTracker(CompletionTracker::new()),
        }
    }

    /// Returns a local view of this fence cell.
    #[inline]
    pub fn local(&self) -> LocalRFenceCell<'_> {
        LocalRFenceCell(self)
    }

    /// Returns a remote view of this fence cell.
    #[inline]
    pub fn remote(&self) -> RemoteRFenceCell<'_> {
        RemoteRFenceCell(self)
    }
}

/// Fence queues and synchronization state for every hart in the boot topology.
static RFENCE_CELLS: Once<PerHart<RFenceCell>> = Once::new();

/// Creates one fence cell per enabled hart on the boot hart.
///
/// The caller must run this after Runtime publishes the hart topology and
/// before any hart enqueues or services a remote fence.
pub(super) fn init() {
    RFENCE_CELLS.call_once(|| {
        PerHart::new(|_| RFenceCell::new())
            .expect("BUG: per-hart RFENCE state requires a published hart topology")
    });
}

/// Borrows a validated hart's fence cell.
pub(super) fn rfence_cell(hart: HartId) -> &'static RFenceCell {
    RFENCE_CELLS
        .get()
        .expect("BUG: per-hart RFENCE state used before initialization")
        .get(hart)
}

/// A view of an [`RFenceCell`] for operations on the current hart.
pub struct LocalRFenceCell<'a>(&'a RFenceCell);

/// A view of an [`RFenceCell`] for operations from other harts.
pub struct RemoteRFenceCell<'a>(&'a RFenceCell);

impl LocalRFenceCell<'_> {
    /// Acquires exclusive ownership of this hart's outgoing RFENCE batch.
    pub fn begin_batch(&self) -> Option<CompletionBatch<'_>> {
        self.0.completions.0.begin_batch()
    }

    /// Returns the next fence operation from the queue, if any.
    pub fn get(&self) -> Option<Request<LocalFence>> {
        self.0.queue.0.pop()
    }
}

impl RemoteRFenceCell<'_> {
    /// Cancels this source's queued request after an IPI send failure.
    pub fn cancel(&self, id: RequestId) -> bool {
        self.0.queue.0.cancel(id)
    }

    /// Attempts to enqueue a fence operation, returning whether it succeeded.
    #[inline]
    pub fn try_push(&self, item: Request<LocalFence>) -> bool {
        self.0.queue.0.try_push(item)
    }

    /// Publishes the execution outcome and acknowledges exactly this request.
    pub fn complete(&self, id: RequestId, result: Result<(), ()>) -> bool {
        self.0.completions.0.complete(id, result)
    }
}
