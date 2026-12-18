//! Lock-free multi-hart remote fence coordination over firmware IPIs.

use core::{
    cell::UnsafeCell,
    hint::spin_loop,
    sync::atomic::{AtomicBool, Ordering, fence},
};

use super::FenceOp;
use crate::{
    Error, Result,
    hart::{HartId, HartSet, PerHart, set::AtomicHartSet},
    ipi, irq,
    sync::Once,
};

#[repr(align(128))]
struct CacheAligned<T>(T);

struct FencePayload {
    op: UnsafeCell<FenceOp>,
}

// SAFETY: `op` has no concurrent readers or writers:
// 1. Only the owning hart writes `op` in `flush`, with local IRQs masked and its reservation bit held.
// 2. Writing `op` and setting `outstanding` happen before any `inbox.insert(cur, Release)`.
// 3. Remote harts read `op` only after `inbox.take_all(Acquire)` and before `outstanding.remove(..., Release)`.
// 4. Failed IPIs clear a target's `outstanding` bit only after reclaiming its unclaimed inbox bit.
// 5. The sender waits for `is_only(cur)` and runs `fence(Acquire)` before returning or reusing `op`.
unsafe impl Sync for FencePayload {}

struct FenceCompletion {
    outstanding: AtomicHartSet,
    failed: AtomicBool,
}

struct FenceSlot {
    payload: CacheAligned<FencePayload>,
    completion: CacheAligned<FenceCompletion>,
    inbox: CacheAligned<AtomicHartSet>,
}

impl FenceSlot {
    fn new() -> Self {
        Self {
            payload: CacheAligned(FencePayload {
                op: UnsafeCell::new(FenceOp::Instruction),
            }),
            completion: CacheAligned(FenceCompletion {
                outstanding: AtomicHartSet::new(),
                failed: AtomicBool::new(false),
            }),
            inbox: CacheAligned(AtomicHartSet::new()),
        }
    }
}

struct RemoteFence {
    slots: PerHart<FenceSlot>,
}

static REMOTE_FENCE: Once<RemoteFence> = Once::new();
static OBSERVER: Once<fn(FenceOp)> = Once::new();

/// Initializes per-hart remote fence state alongside the firmware IPI service.
pub(crate) fn init_remote() -> Result<()> {
    REMOTE_FENCE
        .init(RemoteFence {
            slots: PerHart::new(|_| FenceSlot::new()),
        })
        .map(|_| ())
}

/// Registers an observer invoked on the executing hart after each successful fence in [`flush_remote`].
///
/// Runs synchronously in M-mode with local machine interrupts disabled and must not block;
/// re-entering [`flush_remote`] returns [`Error::InvalidState`].
/// Returns [`Error::AlreadyAvailable`] if already registered.
pub fn set_observer(observer: fn(FenceOp)) -> Result<()> {
    OBSERVER.init(observer).map(|_| ())
}

/// Executes `op` across `targets` and waits until every target completes it.
///
/// # Errors
///
/// - [`Error::InvalidState`] if firmware IPIs are uninitialized or called re-entrantly from an observer.
/// - [`Error::Failed`] if remote IPI dispatch or remote fence execution fails.
/// - Propagates [`FenceOp::execute`] errors on the self-only fast path.
///
/// # Liveness
///
/// - Every target hart must eventually service firmware IPIs (not halted or stuck in M-mode).
/// - Callers must not hold locks that a target hart may spin on with local IRQs disabled.
pub fn flush_remote(targets: &HartSet, op: FenceOp) -> Result<()> {
    if targets.is_empty() {
        return Ok(());
    }
    let cur = HartId::current();
    if targets.is_only(cur) {
        return execute_local(op);
    }
    let remote = REMOTE_FENCE.get().ok_or(Error::InvalidState)?;
    let _irq = irq::disable_local();
    remote.flush(cur, targets, op)
}

/// Drains one pass of pending remote fence requests targeting `hart` during IPI handling.
pub(crate) fn handle_ipi(hart: HartId) {
    let remote = REMOTE_FENCE
        .get()
        .expect("BUG: RFENCE IPI received before remote fence initialization");
    // Drain one pass per trap so continuous RFENCE traffic cannot starve `IpiEvent::Supervisor`;
    // any post after `Ipi::process_pending`'s `swap(0, Acquire)` re-arms the hardware interrupt.
    remote.drain_pending(hart);
}

fn execute_local(op: FenceOp) -> Result<()> {
    op.execute()?;
    if let Some(&observer) = OBSERVER.get() {
        observer(op);
    }
    Ok(())
}

impl RemoteFence {
    fn flush(&self, cur: HartId, targets: &HartSet, op: FenceOp) -> Result<()> {
        let slot = self.slots.get(cur);
        // Wait anchor for `is_only(cur)` and soundness guard against synchronous observer re-entry.
        if !slot.completion.0.outstanding.insert(cur, Ordering::Relaxed) {
            return Err(Error::InvalidState);
        }

        // SAFETY: Holding the reservation bit with local IRQs masked guarantees exclusive access before publish.
        unsafe { slot.payload.0.op.get().write(op) };
        slot.completion.0.failed.store(false, Ordering::Relaxed);

        let run_local = targets.contains(cur);
        // Set all expected bits before posting to any inbox so consumer removals happen-after this union.
        slot.completion
            .0
            .outstanding
            .union_from(targets, Ordering::Relaxed);

        let mut dispatch_failed = false;
        for target in targets.iter_after(cur) {
            if target == cur {
                continue;
            }
            let inbox = &self.slots.get(target).inbox.0;
            inbox.insert(cur, Ordering::Release);
            if ipi::send_rfence(target).is_err() {
                dispatch_failed = true;
                // Clear unclaimed bits and keep dispatching remaining targets because `outstanding` already includes all of them.
                if inbox.remove(cur, Ordering::Relaxed) {
                    slot.completion
                        .0
                        .outstanding
                        .remove(target, Ordering::Relaxed);
                }
            }
        }

        if run_local && execute_local(op).is_err() {
            dispatch_failed = true;
        }

        while !slot
            .completion
            .0
            .outstanding
            .is_only(cur, Ordering::Relaxed)
        {
            if !self.drain_pending(cur) {
                spin_loop();
            }
        }

        // Synchronize with every remote `outstanding.remove(..., Release)` before reading `failed` or reusing `op`.
        fence(Ordering::Acquire);
        let remote_failed = slot.completion.0.failed.load(Ordering::Relaxed);
        slot.completion.0.outstanding.remove(cur, Ordering::Relaxed);
        if dispatch_failed || remote_failed {
            Err(Error::Failed)
        } else {
            Ok(())
        }
    }

    fn drain_pending(&self, hart: HartId) -> bool {
        // Empty-word Relaxed pre-check is ordered by `Ipi::process_pending`'s Acquire swap, and retried in `flush`.
        self.slots
            .get(hart)
            .inbox
            .0
            .take_all(Ordering::Acquire, |source| {
                let src_slot = self.slots.get(source);
                // SAFETY: `take_all(Acquire)` synchronized with `source`'s publish and `outstanding` pins `op` until cleared below.
                let op = unsafe { src_slot.payload.0.op.get().read() };
                if execute_local(op).is_err() {
                    src_slot.completion.0.failed.store(true, Ordering::Relaxed);
                }
                src_slot
                    .completion
                    .0
                    .outstanding
                    .remove(hart, Ordering::Release);
            })
    }
}
