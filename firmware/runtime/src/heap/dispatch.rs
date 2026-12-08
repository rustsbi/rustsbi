//! Checked conversion between policy-owned slots and Rust allocations.

use core::{alloc::Layout, ptr::NonNull};

use super::{GlobalHeapAllocator, SlotSizeMap, memory::HeapArena};

pub(super) struct HeapDispatch<'a> {
    allocator: &'a dyn GlobalHeapAllocator,
    size_map: SlotSizeMap,
    arena: HeapArena,
}

impl<'a> HeapDispatch<'a> {
    pub(super) const fn new(
        allocator: &'a dyn GlobalHeapAllocator,
        size_map: SlotSizeMap,
        arena: HeapArena,
    ) -> Self {
        Self {
            allocator,
            size_map,
            arena,
        }
    }

    pub(super) fn alloc(&self, request: Layout) -> *mut u8 {
        let Some(slot_layout) = self.size_map.slot_layout(request) else {
            return core::ptr::null_mut();
        };
        let Ok(slot) = self.allocator.alloc(slot_layout) else {
            return core::ptr::null_mut();
        };
        if slot.size_bytes() != slot_layout.size()
            || !slot.start_addr().is_multiple_of(slot_layout.align())
            || !self.arena.contains(&slot)
        {
            self.allocator.dealloc(slot);
            return core::ptr::null_mut();
        }
        slot.into_pointer().as_ptr()
    }

    /// Returns an allocation to the policy as its original slot.
    ///
    /// # Safety
    ///
    /// `pointer` and `request` must identify a live allocation returned by
    /// this dispatch, transferred back exactly once.
    pub(super) unsafe fn dealloc(&self, pointer: *mut u8, request: Layout) {
        let slot_layout = self
            .size_map
            .slot_layout(request)
            .expect("a live allocation has a representable slot layout");
        let pointer = NonNull::new(pointer).expect("a live allocation has a non-null pointer");
        // SAFETY: Every allocation was checked against this fixed map and arena.
        let slot = unsafe { self.arena.reclaim(pointer, slot_layout.size()) };
        self.allocator.dealloc(slot);
    }
}
