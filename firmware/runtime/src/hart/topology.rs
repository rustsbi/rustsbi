//! Hardware hart table, stack/tp location assembly, and dynamic per-hart storage.

use alloc::boxed::Box;
use core::{
    cell::RefCell,
    sync::atomic::{AtomicPtr, AtomicUsize, Ordering},
};
use csr::{Read, standard::isa::privileged::machine::Mhartid};

use super::{HartId, hart_local, local};
use crate::{Error, Result, irq};

/// Reserved header bytes at the top of each hart's stack storing its `.hart_local` base.
///
/// `stack_top` points to this 16-byte-aligned header so both `sp` and `mscratch`
/// stay 16-byte aligned while `0(stack_top)` holds the hart's `tp` value.
pub(crate) const STACK_HEADER_BYTES: usize = 16;

hart_local! {
    /// Immutable per-hart [`HartId`] initialized during topology publication for O(1) reads.
    static CURRENT_HART: HartId = HartId { raw: 0, index: 0 };
}

#[repr(C)]
pub(crate) struct HartEntry {
    pub(crate) raw_id: usize,
    pub(crate) stack_top: usize,
    pub(crate) hart_local: usize,
}

/// Entry-assembly view of the published hart table.
#[repr(C)]
pub(crate) struct HartTable {
    entries: AtomicPtr<HartEntry>,
    count: AtomicUsize,
}

// The stack-independent entry path reads these native-word offsets directly.
const _: () = {
    assert!(core::mem::offset_of!(HartTable, entries) == 0);
    assert!(core::mem::offset_of!(HartTable, count) == size_of::<usize>());
    assert!(core::mem::offset_of!(HartEntry, raw_id) == 0);
    assert!(core::mem::offset_of!(HartEntry, stack_top) == size_of::<usize>());
    assert!(core::mem::offset_of!(HartEntry, hart_local) == 2 * size_of::<usize>());
    assert!(size_of::<HartEntry>() == 3 * size_of::<usize>());
};

/// The hart table consumed by [`locate_stack`] and [`HartId`] lookups.
pub(crate) static HART_TABLE: HartTable = HartTable {
    entries: AtomicPtr::new(core::ptr::null_mut()),
    count: AtomicUsize::new(0),
};

pub(crate) fn is_published() -> bool {
    !HART_TABLE.entries.load(Ordering::Acquire).is_null()
}

fn entries() -> Option<&'static [HartEntry]> {
    let ptr = HART_TABLE.entries.load(Ordering::Acquire);
    if ptr.is_null() {
        return None;
    }
    let len = HART_TABLE.count.load(Ordering::Relaxed);
    // SAFETY: `publish` leaks an immutable `Box<[HartEntry]>` of length `len`
    // and writes `count` before publishing `entries` with Release ordering.
    Some(unsafe { core::slice::from_raw_parts(ptr, len) })
}

pub(super) fn published_entries() -> &'static [HartEntry] {
    entries().expect("hart topology not published")
}

/// Publishes the validated hart table, initializes per-hart `.hart_local`
/// storage, and writes each hart's `.hart_local` base into its stack header.
///
/// # Safety
///
/// Every entry's `stack_top` must point to an exclusive, writable, 16-byte-aligned
/// [`STACK_HEADER_BYTES`] header at the top of that hart's stack above any live frames.
pub(crate) unsafe fn publish(mut entries: Box<[HartEntry]>) {
    assert!(!is_published(), "hart topology already initialized");
    assert!(!entries.is_empty(), "hart topology must not be empty");
    assert!(
        entries
            .windows(2)
            .all(|pair| pair[0].raw_id < pair[1].raw_id),
        "hart topology must be strictly sorted"
    );
    let len = entries.len();
    let (base, stride) = local::init(len);
    for (index, entry) in entries.iter_mut().enumerate() {
        // SAFETY: `publish` owns every newly initialized clone before publication.
        unsafe {
            let clone_base = base.add(index * stride);
            let hart_local = clone_base as usize;
            entry.hart_local = hart_local;
            CURRENT_HART.init_clone(
                clone_base,
                HartId {
                    raw: entry.raw_id,
                    index,
                },
            );
            // SAFETY: Caller guarantees `stack_top` holds an exclusive writable header slot.
            (entry.stack_top as *mut usize).write(hart_local);
        }
    }
    let ptr = Box::leak(entries).as_mut_ptr();
    HART_TABLE.count.store(len, Ordering::Relaxed);
    HART_TABLE.entries.store(ptr, Ordering::Release);
}

/// Selects the current hart's initialized `sp` and `tp` without using a stack.
///
/// # Safety
///
/// Entry/exit helper only. The caller must be ready to discard its old call chain.
#[unsafe(naked)]
pub unsafe extern "C" fn locate_stack() {
    core::arch::naked_asm!(
        "csrr t1, mhartid",
        "la t0, {table}",
        ".if {xlen} == 64",
        "ld t2, 0(t0)",
        ".else",
        "lw t2, 0(t0)",
        ".endif",
        "fence r, rw",
        "beqz t2, {fail}",
        ".if {xlen} == 64",
        "ld t0, 8(t0)",
        ".else",
        "lw t0, 4(t0)",
        ".endif",
        "1:",
        "beqz t0, {fail}",
        ".if {xlen} == 64",
        "ld t3, 0(t2)",
        ".else",
        "lw t3, 0(t2)",
        ".endif",
        "beq t1, t3, 2f",
        "addi t2, t2, {entry_size}",
        "addi t0, t0, -1",
        "j 1b",
        "2:",
        ".if {xlen} == 64",
        "ld sp, 8(t2)",
        "ld tp, 16(t2)",
        ".else",
        "lw sp, 4(t2)",
        "lw tp, 8(t2)",
        ".endif",
        "ret",
        xlen = const usize::BITS,
        entry_size = const size_of::<HartEntry>(),
        table = sym HART_TABLE,
        fail = sym crate::instruction::halt_hart,
    );
}

impl HartId {
    /// Returns the current hart's identifier in O(1) via `.hart_local`.
    ///
    /// Valid everywhere after Runtime finishes bootstrap and sets `tp`.
    #[inline]
    pub fn current() -> Self {
        *CURRENT_HART.current()
    }

    /// Returns the current hart's identifier if the boot topology has been published.
    ///
    /// Intended for panic handlers or pre-bootstrap diagnostics.
    #[inline]
    pub fn try_current() -> Option<Self> {
        if local::is_ready() {
            Some(*CURRENT_HART.current())
        } else {
            Self::from_raw(Mhartid::read().bits()).ok()
        }
    }

    /// Validates a raw hardware hart identifier from external input (such as SBI).
    #[inline]
    pub fn from_raw(raw: usize) -> Result<Self> {
        let entries = entries().ok_or(Error::InvalidState)?;
        if entries.get(raw).is_some_and(|entry| entry.raw_id == raw) {
            return Ok(Self { raw, index: raw });
        }
        let index = entries
            .binary_search_by_key(&raw, |entry| entry.raw_id)
            .map_err(|_| Error::InvalidParam)?;
        Ok(Self { raw, index })
    }

    /// Returns the number of enabled harts, or zero before boot publication.
    pub fn count() -> usize {
        entries().map_or(0, <[HartEntry]>::len)
    }

    /// Returns the exclusive upper bound (`max_raw + 1`) of enabled hardware hart IDs.
    pub fn raw_id_limit() -> Result<usize> {
        let entries = entries().ok_or(Error::InvalidState)?;
        let last = entries.last().ok_or(Error::InvalidState)?;
        last.raw_id.checked_add(1).ok_or(Error::InvalidParam)
    }

    /// Iterates over enabled harts in ascending hardware-ID order.
    pub fn all() -> impl DoubleEndedIterator<Item = Self> + ExactSizeIterator {
        entries()
            .unwrap_or(&[])
            .iter()
            .enumerate()
            .map(|(index, entry)| Self {
                raw: entry.raw_id,
                index,
            })
    }
}

/// A value for each hart in Runtime's published topology.
pub struct PerHart<T> {
    slots: Box<[T]>,
}

impl<T> PerHart<T> {
    /// Builds one value per enabled hart in [`HartId::all`] order.
    ///
    /// Panics if called before Runtime publishes the boot topology.
    pub fn new(init: impl FnMut(HartId) -> T) -> Self {
        assert!(
            is_published(),
            "PerHart::new called before topology publication"
        );
        let slots: Box<[T]> = HartId::all().map(init).collect();
        Self { slots }
    }

    /// Borrows the value for a hart validated by Runtime's topology.
    #[inline]
    pub fn get(&self, hart: HartId) -> &T {
        &self.slots[hart.index()]
    }

    /// Mutably borrows the value for a hart validated by Runtime's topology.
    #[inline]
    pub fn get_mut(&mut self, hart: HartId) -> &mut T {
        &mut self.slots[hart.index()]
    }
}

/// Per-hart storage with lock-free interior mutability accessible only on the owning hart.
pub struct PerHartCell<T> {
    slots: Box<[RefCell<T>]>,
}

// SAFETY: Every access borrows only the slot belonging to `HartId::current()` while local
// machine interrupts are disabled, so no two harts or nested handlers can alias a slot.
unsafe impl<T: Send> Sync for PerHartCell<T> {}

impl<T> PerHartCell<T> {
    /// Builds one hart-local cell per enabled hart in [`HartId::all`] order.
    ///
    /// Panics if called before Runtime publishes the boot topology.
    pub fn new(mut init: impl FnMut(HartId) -> T) -> Self {
        assert!(
            is_published(),
            "PerHartCell::new called before topology publication"
        );
        let slots: Box<[RefCell<T>]> = HartId::all().map(|hart| RefCell::new(init(hart))).collect();
        Self { slots }
    }

    /// Disables local interrupts and mutably borrows the current hart's value.
    #[inline]
    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let _irq = irq::disable_local();
        let mut guard = self.slots[HartId::current().index()].borrow_mut();
        f(&mut guard)
    }
}
