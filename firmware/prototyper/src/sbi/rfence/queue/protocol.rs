//! Host-testable identities, queue ownership, and completion publication.

#![forbid(unsafe_code)]

#[cfg(not(test))]
use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicUsize, Ordering};
use spin::{Mutex, MutexGuard};
#[cfg(test)]
use std::collections::VecDeque;

/// Identifies one remote fence request for its entire lifetime.
///
/// The source hart is part of the identity because generations are allocated
/// independently by each source. A generation is never reused after overflow;
/// refusing new requests is safer than allowing an old queue entry to be
/// acknowledged as a newer request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequestId {
    source_hart: usize,
    generation: u64,
}

impl RequestId {
    /// Returns the source hart's hardware ID.
    pub const fn source_hart(self) -> usize {
        self.source_hart
    }
}

/// A remote fence request owned by the receiver after it is dequeued.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Request<T> {
    pub id: RequestId,
    pub op: T,
}

/// Capacity of the per-hart fence operation queue.
pub const QUEUE_CAP: usize = 16;

/// Requests sent to one hart, protected while queued, claimed, or cancelled.
pub struct RequestQueue<T> {
    entries: Mutex<VecDeque<Request<T>>>,
}

impl<T> RequestQueue<T> {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(VecDeque::new()),
        }
    }

    pub fn try_push(&self, item: Request<T>) -> bool {
        // Give the caller a chance to service local work when a remote
        // queue is busy; spinning on its lock can block mutual progress.
        let Some(mut queue) = self.entries.try_lock() else {
            return false;
        };
        if queue.len() >= QUEUE_CAP {
            return false;
        }
        queue.push_back(item);
        true
    }

    pub fn pop(&self) -> Option<Request<T>> {
        self.entries.lock().pop_front()
    }

    /// Cancels only a request that the receiver has not yet claimed.
    pub fn cancel(&self, id: RequestId) -> bool {
        let mut queue = self.entries.lock();
        let Some(index) = queue.iter().position(|request| request.id == id) else {
            return false;
        };
        queue.remove(index);
        true
    }
}

impl<T> Default for RequestQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Outstanding requests originating from one hart.
pub struct CompletionTracker {
    batch_owner: Mutex<()>,
    pending: AtomicUsize,
    state: Mutex<CompletionState>,
}

struct CompletionState {
    next_generation: u64,
    entries: VecDeque<PendingCompletion>,
}

struct PendingCompletion {
    id: RequestId,
    result: Option<Result<(), ()>>,
}

impl CompletionTracker {
    pub fn new() -> Self {
        Self {
            batch_owner: Mutex::new(()),
            pending: AtomicUsize::new(0),
            state: Mutex::new(CompletionState {
                next_generation: 0,
                entries: VecDeque::new(),
            }),
        }
    }

    /// Acquires exclusive ownership of one source-hart dispatch batch.
    pub fn begin_batch(&self) -> Option<CompletionBatch<'_>> {
        Some(CompletionBatch {
            tracker: self,
            _owner: self.batch_owner.try_lock()?,
        })
    }

    /// Publishes the per-request outcome and accepts exactly one acknowledgement.
    pub fn complete(&self, id: RequestId, result: Result<(), ()>) -> bool {
        let mut state = self.state.lock();
        let Some(completion) = state
            .entries
            .iter_mut()
            .find(|completion| completion.id == id)
        else {
            return false;
        };
        if completion.result.is_some() {
            return false;
        }
        completion.result = Some(result);

        let previous = self
            .pending
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |pending| {
                pending.checked_sub(1)
            })
            .expect("BUG: RFENCE completion underflow");
        debug_assert!(previous > 0);
        true
    }
}

/// Exclusive access to one dispatch's completion state.
pub struct CompletionBatch<'a> {
    tracker: &'a CompletionTracker,
    _owner: MutexGuard<'a, ()>,
}

impl CompletionBatch<'_> {
    pub fn is_sync(&self) -> bool {
        self.tracker.pending.load(Ordering::Acquire) == 0
    }

    pub fn reserve(&self, source_hart: usize) -> Option<RequestId> {
        let mut state = self.tracker.state.lock();
        let generation = state.next_generation;
        let next_generation = generation.checked_add(1)?;
        let id = RequestId {
            source_hart,
            generation,
        };

        state
            .entries
            .push_back(PendingCompletion { id, result: None });
        if self
            .tracker
            .pending
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |pending| {
                pending.checked_add(1)
            })
            .is_err()
        {
            let removed = state.entries.pop_back();
            debug_assert!(removed.is_some_and(|completion| completion.id == id));
            return None;
        }
        state.next_generation = next_generation;
        Some(id)
    }

    /// Consumes outcomes after [`Self::is_sync`] has observed completion.
    pub fn take_failure(&self) -> bool {
        assert!(
            self.is_sync(),
            "BUG: RFENCE batch consumed before completion"
        );
        let mut state = self.tracker.state.lock();
        let all_completed = state
            .entries
            .iter()
            .all(|completion| completion.result.is_some());
        assert!(
            all_completed,
            "BUG: RFENCE completed before all results were published"
        );
        let failed = state
            .entries
            .iter()
            .any(|completion| !matches!(completion.result, Some(Ok(()))));
        state.entries.clear();
        failed
    }
}

impl Drop for CompletionBatch<'_> {
    fn drop(&mut self) {
        assert!(
            self.is_sync(),
            "BUG: RFENCE batch dropped with pending requests"
        );
        assert!(
            self.tracker.state.lock().entries.is_empty(),
            "BUG: RFENCE batch dropped before collecting its results"
        );
    }
}

impl Default for CompletionTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Barrier},
        thread,
    };

    #[test]
    fn completion_publishes_one_result_and_aggregates_failures() {
        let tracker = CompletionTracker::new();
        let batch = tracker.begin_batch().unwrap();
        let success = batch.reserve(3).unwrap();
        let failure = batch.reserve(3).unwrap();

        assert_eq!(success.source_hart(), 3);
        assert!(!batch.is_sync());
        assert!(tracker.complete(success, Ok(())));
        assert!(tracker.complete(failure, Err(())));
        assert!(!tracker.complete(failure, Ok(())));
        assert!(batch.is_sync());
        assert!(batch.take_failure());
        assert!(!batch.take_failure());
    }

    #[test]
    fn generation_and_pending_overflow_do_not_wrap_or_leak_entries() {
        let generations = CompletionTracker::new();
        generations.state.lock().next_generation = u64::MAX;
        let generation_batch = generations.begin_batch().unwrap();
        assert!(generation_batch.reserve(1).is_none());
        assert!(generations.state.lock().entries.is_empty());

        let pending = CompletionTracker::new();
        pending.pending.store(usize::MAX, Ordering::Relaxed);
        let pending_batch = pending.begin_batch().unwrap();
        assert!(pending_batch.reserve(1).is_none());
        assert!(pending.state.lock().entries.is_empty());
        assert!(!pending_batch.is_sync());
        pending.pending.store(0, Ordering::Relaxed);
        assert!(pending_batch.is_sync());
    }

    #[test]
    fn only_one_dispatch_batch_can_own_completion_state() {
        let tracker = CompletionTracker::new();
        let batch = tracker.begin_batch().unwrap();

        assert!(tracker.begin_batch().is_none());
        drop(batch);
        assert!(tracker.begin_batch().is_some());
    }

    #[test]
    fn cancellation_and_dequeue_have_one_owner() {
        let queue = Arc::new(RequestQueue::new());
        let tracker = CompletionTracker::new();
        let batch = tracker.begin_batch().unwrap();
        let id = batch.reserve(2).unwrap();
        assert!(queue.try_push(Request { id, op: 42 }));

        let gate = Arc::new(Barrier::new(3));
        let cancel_queue = Arc::clone(&queue);
        let cancel_gate = Arc::clone(&gate);
        let cancel = thread::spawn(move || {
            cancel_gate.wait();
            cancel_queue.cancel(id)
        });
        let pop_queue = Arc::clone(&queue);
        let pop_gate = Arc::clone(&gate);
        let pop = thread::spawn(move || {
            pop_gate.wait();
            pop_queue.pop()
        });

        gate.wait();
        let cancelled = cancel.join().unwrap();
        let dequeued = pop.join().unwrap();
        assert_ne!(cancelled, dequeued.is_some());
        assert!(dequeued.is_none_or(|request| request.id == id));
        assert!(tracker.complete(id, if cancelled { Err(()) } else { Ok(()) }));
        assert!(batch.is_sync());
        assert_eq!(batch.take_failure(), cancelled);
    }

    #[test]
    fn concurrent_duplicate_acknowledgements_complete_once() {
        let tracker = Arc::new(CompletionTracker::new());
        let batch = tracker.begin_batch().unwrap();
        let id = batch.reserve(4).unwrap();
        let gate = Arc::new(Barrier::new(3));
        let mut acknowledgements = Vec::new();

        for result in [Ok(()), Err(())] {
            let tracker = Arc::clone(&tracker);
            let gate = Arc::clone(&gate);
            acknowledgements.push(thread::spawn(move || {
                gate.wait();
                tracker.complete(id, result)
            }));
        }

        gate.wait();
        let mut completed = 0;
        for acknowledgement in acknowledgements {
            if acknowledgement.join().unwrap() {
                completed += 1;
            }
        }
        assert_eq!(completed, 1);
        assert!(batch.is_sync());
        let _ = batch.take_failure();
    }
}
