//! Two-stage stack setup for the enabled hart topology.

use alloc::vec::Vec;
use core::{cell::UnsafeCell, mem::MaybeUninit};
use csr::{Read, standard::isa::privileged::machine::Mhartid};

use crate::{
    Error, Result,
    device_tree::BootDeviceTree,
    hart::{self, HartEntry, STACK_HEADER_BYTES},
    memory::{LinkedImage, PhysAddr, PhysAddrRange, PhysicalMemoryMap},
    trap::entry::FRAME_BYTES,
};

/// Linker-owned storage used first for discovery, then by the boot hart.
#[repr(C, align(128))]
pub struct BootStack<const SIZE: usize>(UnsafeCell<MaybeUninit<[u8; SIZE]>>);

// SAFETY: No safe method exposes the bytes. Startup serializes discovery,
// then assigns this storage exclusively to the selected boot hart's stack.
unsafe impl<const SIZE: usize> Sync for BootStack<SIZE> {}

impl<const SIZE: usize> BootStack<SIZE> {
    /// Creates uninitialized stack storage for a firmware static.
    pub const fn uninit() -> Self {
        assert!(
            SIZE.is_multiple_of(core::mem::align_of::<Self>()),
            "stack size must be a multiple of the stack alignment"
        );
        assert!(
            SIZE > FRAME_BYTES + STACK_HEADER_BYTES,
            "stack size must exceed the trap frame and stack header"
        );
        Self(UnsafeCell::new(MaybeUninit::uninit()))
    }

    pub(super) fn range(&self) -> Result<PhysAddrRange> {
        PhysAddrRange::from_start_len(PhysAddr::new(self.0.get().addr()), SIZE)
    }
}

/// Initializes the shared hart topology, per-hart stacks, and memory map before policy boot.
///
/// # Safety
///
/// Called once by the elected boot hart under `BOOT_LOCK` while running below
/// `boot_stack.end() - STACK_HEADER_BYTES`, with exclusive RAM after the linked
/// image for secondary hart stacks.
pub(super) unsafe fn init_topology_and_memory<const SIZE: usize>(
    boot_stack: &'static BootStack<SIZE>,
    capacity: usize,
    device_tree: &BootDeviceTree,
    next_stage_entry: PhysAddr,
    dynamic_info_range: Option<PhysAddrRange>,
) -> Result<PhysicalMemoryMap> {
    if hart::topology_is_published() {
        return Err(Error::AlreadyAvailable);
    }
    let (mut entries, boot_index) = collect_hart_entries(device_tree, capacity)?;

    let linked = LinkedImage::current()?.range();
    let image_end = linked.end();
    let boot = boot_stack.range()?;
    let stack_alignment = core::mem::align_of::<BootStack<SIZE>>();
    if !linked.contains(boot) || !image_end.is_aligned_to(stack_alignment) {
        return Err(Error::InvalidParam);
    }

    let extra_size = (entries.len() - 1)
        .checked_mul(SIZE)
        .ok_or(Error::InvalidAddress)?;
    let end = image_end
        .checked_add(extra_size)
        .ok_or(Error::InvalidAddress)?;
    let firmware = PhysAddrRange::new(linked.start(), end)?;
    if extra_size != 0 {
        let stacks = PhysAddrRange::new(image_end, end)?;
        let dtb = device_tree.source_range();
        if stacks.overlaps(dtb)
            || stacks.contains_address(next_stage_entry)
            || dynamic_info_range.is_some_and(|range| stacks.overlaps(range))
        {
            return Err(Error::Denied);
        }
    }

    let (ram, reserved) = device_tree.memory_ranges()?;
    let mut memory = PhysicalMemoryMap::new(linked, ram, reserved)?;
    device_tree.validate_destination(
        firmware,
        next_stage_entry,
        dynamic_info_range,
        memory.ram_ranges(),
    )?;
    if linked != firmware {
        memory.extend_firmware_to(firmware.end())?;
    }

    let mut top = image_end;
    for (index, entry) in entries.iter_mut().enumerate() {
        let stack_end = if index == boot_index {
            boot.end().as_usize()
        } else {
            top = top
                .checked_add(SIZE)
                .expect("validated secondary stack extent");
            top.as_usize()
        };
        entry.stack_top = stack_end - STACK_HEADER_BYTES;
    }
    // SAFETY: Every `stack_top` reserves an exclusive 16-byte header above all live frames.
    unsafe { hart::publish_topology(entries.into_boxed_slice()) };
    Ok(memory)
}

fn collect_hart_entries(
    device_tree: &BootDeviceTree,
    capacity: usize,
) -> Result<(Vec<HartEntry>, usize)> {
    let mut entries = Vec::new();
    for raw_id in device_tree.view().hart_ids()? {
        if entries.len() == capacity {
            return Err(Error::Failed);
        }
        entries.push(HartEntry {
            raw_id: raw_id?,
            stack_top: 0,
            hart_local: 0,
        });
    }
    entries.sort_unstable_by_key(|entry| entry.raw_id);
    if entries.is_empty()
        || entries
            .windows(2)
            .any(|pair| pair[0].raw_id == pair[1].raw_id)
    {
        return Err(Error::InvalidParam);
    }
    let boot_index = entries
        .binary_search_by_key(&Mhartid::read().bits(), |entry| entry.raw_id)
        .map_err(|_| Error::InvalidParam)?;
    Ok((entries, boot_index))
}
