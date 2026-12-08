//! Immutable mapping from hardware hart IDs to compact storage indices.

use crate::{Error, Result};
use alloc::boxed::Box;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use spin::Once;

use super::{HartId, local};

/// Bytes reserved at the top of every per-hart stack to store its `.hart_local` base.
pub(crate) const STACK_HEADER_BYTES: usize = 16;

#[repr(C)]
pub(crate) struct HartEntry {
    pub(crate) raw_id: usize,
    pub(crate) stack_top: usize,
    pub(crate) hart_local: usize,
}

/// Entry-assembly view of the published hart table.
///
/// The pointer and count occupy the first two native words.
/// Safe code cannot modify them.
/// Records are owned by Runtime for the firmware's lifetime.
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

/// The hart table consumed by the stack-independent entry path.
pub(crate) static HART_TABLE: HartTable = HartTable {
    entries: AtomicPtr::new(core::ptr::null_mut()),
    count: AtomicUsize::new(0),
};

static ENTRIES: Once<Box<[HartEntry]>> = Once::new();

pub(crate) fn publish(mut entries: Box<[HartEntry]>) {
    assert!(!ENTRIES.is_completed(), "hart topology already initialized");
    // SAFETY: Called once on the boot hart while secondary harts have not entered Rust.
    let (local_base, local_stride) = unsafe { local::init(entries.len()) };
    for (index, entry) in entries.iter_mut().enumerate() {
        entry.hart_local = local_base + index * local_stride;
        // SAFETY: `entry.stack_top` points to the 16-byte reserved header at the
        // top of this hart's stack, exclusively owned by Runtime during publish.
        unsafe {
            (entry.stack_top as *mut usize).write(entry.hart_local);
        }
    }
    let entries = ENTRIES.call_once(|| entries);
    HART_TABLE.count.store(entries.len(), Ordering::Relaxed);
    HART_TABLE
        .entries
        .store(entries.as_ptr().cast_mut(), Ordering::Release);
}

pub(crate) fn from_raw(raw: usize) -> Result<HartId> {
    let entries = ENTRIES.get().ok_or(Error::NotReady)?;
    let index = entries
        .binary_search_by_key(&raw, |entry| entry.raw_id)
        .map_err(|_| Error::InvalidArgs)?;
    Ok(HartId { raw, index })
}

pub(crate) fn count() -> usize {
    ENTRIES.get().map_or(0, |entries| entries.len())
}

pub(crate) fn all() -> impl DoubleEndedIterator<Item = HartId> + ExactSizeIterator {
    ENTRIES
        .get()
        .map_or(&[][..], |entries| entries.as_ref())
        .iter()
        .enumerate()
        .map(|(index, entry)| HartId {
            raw: entry.raw_id,
            index,
        })
}

/// A value for each hart in Runtime's published topology.
pub struct PerHart<T> {
    slots: Box<[T]>,
}

impl<T> PerHart<T> {
    /// Builds one value per enabled hart in [`HartId::all`] order.
    pub fn new(init: impl FnMut(HartId) -> T) -> Result<Self> {
        if HartId::count() == 0 {
            return Err(Error::NotReady);
        }
        let slots: Box<[T]> = HartId::all().map(init).collect();
        Ok(Self { slots })
    }

    /// Borrows the value for a hart validated by Runtime's topology.
    pub fn get(&self, hart: HartId) -> &T {
        &self.slots[hart.index()]
    }

    /// Mutably borrows the value for a hart validated by Runtime's topology.
    pub fn get_mut(&mut self, hart: HartId) -> &mut T {
        &mut self.slots[hart.index()]
    }

    /// Iterates over values in ascending hardware-ID order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.slots.iter()
    }
}
