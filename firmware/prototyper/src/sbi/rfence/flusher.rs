//! Multi-hart remote fence coordinator and completion tracking over firmware IPIs.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use runtime::{
    Result,
    hart::{
        HartId,
        fence::{FenceOp, FlushRange},
    },
    ipi::{self, IpiEvent},
    sync::Once,
};

use crate::sbi::pmu;

const BITS_PER_WORD: usize = usize::BITS as usize;

/// Inline bitmap words per inbox (256 harts on RV64, 128 on RV32).
const INLINE_WORDS: usize = 4;

const BLOCK_WORDS: usize = 16;

const VARIANT_INSTRUCTION: u8 = 0;
const VARIANT_SUPERVISOR: u8 = 1;
const VARIANT_GUEST_PHYSICAL: u8 = 2;
const VARIANT_GUEST_VIRTUAL: u8 = 3;
const VARIANT_MASK: u8 = 0b11;

const FLAG_PAGES: u8 = 1 << 2;
const FLAG_HAS_ASID: u8 = 1 << 3;
const FLAG_HAS_VMID: u8 = 1 << 4;

#[repr(align(128))]
struct WordBlock([AtomicUsize; BLOCK_WORDS]);

impl WordBlock {
    fn new() -> Self {
        Self([const { AtomicUsize::new(0) }; BLOCK_WORDS])
    }
}

/// Per-target pending bitmap (one bit per source hart; each source has at most
/// one synchronous RFENCE in flight while local interrupts are disabled).
#[repr(align(128))]
struct RequestInbox {
    inline: [AtomicUsize; INLINE_WORDS],
    extra: Box<[WordBlock]>,
    word_count: usize,
}

impl RequestInbox {
    fn new(hart_count: usize) -> Self {
        let word_count = hart_count.div_ceil(BITS_PER_WORD);
        let extra_words = word_count.saturating_sub(INLINE_WORDS);
        let extra_blocks = extra_words.div_ceil(BLOCK_WORDS);
        let extra = if extra_blocks == 0 {
            Box::default()
        } else {
            (0..extra_blocks).map(|_| WordBlock::new()).collect()
        };
        Self {
            inline: [const { AtomicUsize::new(0) }; INLINE_WORDS],
            extra,
            word_count,
        }
    }

    #[inline]
    fn word(&self, word_idx: usize) -> &AtomicUsize {
        debug_assert!(word_idx < self.word_count);
        if word_idx < INLINE_WORDS {
            &self.inline[word_idx]
        } else {
            let offset = word_idx - INLINE_WORDS;
            &self.extra[offset / BLOCK_WORDS].0[offset % BLOCK_WORDS]
        }
    }

    #[inline]
    fn word_count(&self) -> usize {
        self.word_count
    }

    #[inline]
    fn post(&self, source_idx: usize) {
        let word_idx = source_idx / BITS_PER_WORD;
        let mask = 1usize << (source_idx % BITS_PER_WORD);
        self.word(word_idx).fetch_or(mask, Ordering::Release);
    }

    fn cancel(&self, source_idx: usize) -> bool {
        let word_idx = source_idx / BITS_PER_WORD;
        let mask = 1usize << (source_idx % BITS_PER_WORD);
        let prev = self.word(word_idx).fetch_and(!mask, Ordering::AcqRel);
        prev & mask != 0
    }

    #[inline]
    fn take_word(&self, word_idx: usize) -> usize {
        let word = self.word(word_idx);
        if word.load(Ordering::Relaxed) == 0 {
            return 0;
        }
        word.swap(0, Ordering::Acquire)
    }
}

/// Active fence parameters published before `RequestInbox::post` (Release)
/// and read by targets after `RequestInbox::take_word` (Acquire).
#[repr(align(128))]
struct PublishedRequest {
    meta: AtomicU8,
    start: AtomicUsize,
    size: AtomicUsize,
    asid: AtomicUsize,
    vmid: AtomicUsize,
}

impl PublishedRequest {
    const fn new() -> Self {
        Self {
            meta: AtomicU8::new(VARIANT_INSTRUCTION),
            start: AtomicUsize::new(0),
            size: AtomicUsize::new(0),
            asid: AtomicUsize::new(0),
            vmid: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn publish(&self, op: FenceOp) {
        let (variant, range, asid, vmid) = match op {
            FenceOp::Instruction => (VARIANT_INSTRUCTION, FlushRange::All, None, None),
            FenceOp::Supervisor { range, asid } => (VARIANT_SUPERVISOR, range, asid, None),
            FenceOp::GuestPhysical { range, vmid } => (VARIANT_GUEST_PHYSICAL, range, None, vmid),
            FenceOp::GuestVirtual { range, asid, vmid } => {
                (VARIANT_GUEST_VIRTUAL, range, asid, Some(vmid))
            }
        };

        let mut meta = variant;
        match range {
            FlushRange::All => {}
            FlushRange::Pages { start, size } => {
                meta |= FLAG_PAGES;
                self.start.store(start, Ordering::Relaxed);
                self.size.store(size, Ordering::Relaxed);
            }
        }
        if let Some(asid) = asid {
            meta |= FLAG_HAS_ASID;
            self.asid.store(asid, Ordering::Relaxed);
        }
        if let Some(vmid) = vmid {
            meta |= FLAG_HAS_VMID;
            self.vmid.store(vmid, Ordering::Relaxed);
        }
        self.meta.store(meta, Ordering::Relaxed);
    }

    #[inline]
    fn load(&self) -> FenceOp {
        let meta = self.meta.load(Ordering::Relaxed);
        let range = if meta & FLAG_PAGES != 0 {
            FlushRange::Pages {
                start: self.start.load(Ordering::Relaxed),
                size: self.size.load(Ordering::Relaxed),
            }
        } else {
            FlushRange::All
        };
        let asid = (meta & FLAG_HAS_ASID != 0).then(|| self.asid.load(Ordering::Relaxed));
        let vmid = (meta & FLAG_HAS_VMID != 0).then(|| self.vmid.load(Ordering::Relaxed));

        match meta & VARIANT_MASK {
            VARIANT_INSTRUCTION => FenceOp::Instruction,
            VARIANT_SUPERVISOR => FenceOp::Supervisor { range, asid },
            VARIANT_GUEST_PHYSICAL => FenceOp::GuestPhysical { range, vmid },
            VARIANT_GUEST_VIRTUAL => FenceOp::GuestVirtual {
                range,
                asid,
                vmid: vmid.expect("BUG: GuestVirtual RFENCE missing VMID"),
            },
            _ => unreachable!("BUG: invalid RFENCE variant tag"),
        }
    }
}

/// Outgoing remote completion counter for one hart, isolated from incoming inbox traffic.
#[repr(align(128))]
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
    inbox: RequestInbox,
    published: PublishedRequest,
    outgoing: PendingBatch,
}

impl HartMailbox {
    fn new(hart_count: usize) -> Self {
        Self {
            inbox: RequestInbox::new(hart_count),
            published: PublishedRequest::new(),
            outgoing: PendingBatch::new(),
        }
    }
}

/// Multi-hart remote fence coordinator backed by lock-free per-hart inboxes and firmware IPIs.
pub(super) struct FenceFlusher {
    mailboxes: Box<[HartMailbox]>,
}

static FLUSHER: Once<FenceFlusher> = Once::new();

impl FenceFlusher {
    /// Allocates per-hart mailboxes, registers the RFENCE IPI handler, and returns the service.
    pub(super) fn init() -> Result<&'static Self> {
        let hart_count = HartId::count();
        let mailboxes = HartId::all()
            .map(|_| HartMailbox::new(hart_count))
            .collect();
        let flusher = FLUSHER.init(Self { mailboxes })?;
        ipi::register(IpiEvent::Rfence, handle_ipi)?;
        Ok(flusher)
    }

    /// Executes `op` across `targets` and waits until every target completes.
    ///
    /// Callers must yield each target hart at most once.
    pub(super) fn flush(
        &self,
        requester: HartId,
        op: FenceOp,
        targets: impl Iterator<Item = HartId>,
    ) -> bool {
        let requester_idx = requester.index();
        let mailbox = &self.mailboxes[requester_idx];
        let outgoing = &mailbox.outgoing;
        if !outgoing.begin() {
            return false;
        }
        mailbox.published.publish(op);

        // Dispatch remote IPIs before running the local fence.
        let mut run_local = false;
        let mut dispatch_failed = false;

        for target in targets {
            if target == requester {
                run_local = true;
                continue;
            }
            if !self.dispatch_remote(requester_idx, target) {
                dispatch_failed = true;
                break;
            }
        }

        if run_local && execute_local(op).is_err() {
            dispatch_failed = true;
        }

        // Always wait for targets already dispatched before reporting any error.
        while !outgoing.is_done() {
            if !self.drain_pending(requester_idx) {
                core::hint::spin_loop();
            }
        }
        !dispatch_failed && !outgoing.has_failed()
    }

    fn dispatch_remote(&self, requester_idx: usize, target: HartId) -> bool {
        let outgoing = &self.mailboxes[requester_idx].outgoing;
        let target_inbox = &self.mailboxes[target.index()].inbox;
        outgoing.add_target();
        target_inbox.post(requester_idx);

        if ipi::send(IpiEvent::Rfence, [target]).is_ok() {
            return true;
        }

        // If the target has not taken our bit yet, retract it and account for
        // the failure here; otherwise the target will still acknowledge it.
        if target_inbox.cancel(requester_idx) {
            outgoing.complete_target(false);
        }
        false
    }

    fn drain_pending(&self, hart_idx: usize) -> bool {
        let inbox = &self.mailboxes[hart_idx].inbox;
        let mut drained = false;

        for word_idx in 0..inbox.word_count() {
            let mut bits = inbox.take_word(word_idx);
            if bits == 0 {
                continue;
            }
            drained = true;

            let base = word_idx * BITS_PER_WORD;
            let mut instruction_bits = 0usize;

            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let source_idx = base + bit;
                let op = self.mailboxes[source_idx].published.load();
                if matches!(op, FenceOp::Instruction) {
                    instruction_bits |= 1usize << bit;
                } else {
                    let success = execute_local(op).is_ok();
                    self.mailboxes[source_idx].outgoing.complete_target(success);
                }
            }

            if instruction_bits != 0 {
                // One `fence.i` covers all sources from this Acquire swap; count PMU per source.
                let success = FenceOp::Instruction.execute().is_ok();
                while instruction_bits != 0 {
                    let bit = instruction_bits.trailing_zeros() as usize;
                    instruction_bits &= instruction_bits - 1;
                    if success {
                        pmu::record(super::received_event(FenceOp::Instruction));
                    }
                    let source_idx = base + bit;
                    self.mailboxes[source_idx].outgoing.complete_target(success);
                }
            }
        }

        drained
    }
}

fn handle_ipi(hart: HartId) {
    let Some(flusher) = FLUSHER.get() else {
        return;
    };
    let hart_idx = hart.index();
    while flusher.drain_pending(hart_idx) {}
}

pub(super) fn execute_local(op: FenceOp) -> Result<()> {
    op.execute()?;
    pmu::record(super::received_event(op));
    Ok(())
}
