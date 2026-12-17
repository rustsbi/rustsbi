//! Boot-time ownership, validation, and next-stage handoff of the firmware FDT.

use alloc::vec::Vec;
use core::mem::size_of;
use fdt::{Fdt, node::FdtNode};
use fdt_patch::{Reservation, format};

use super::{DeviceTreeView, decode_be_u64, decode_raw_reg_range, map_fdt_error};
use crate::{
    Error, Result,
    memory::{LinkedImage, PhysAddr, PhysAddrRange, read_external_byte, write_external_byte},
};

const RUSTSBI_FDT_PADDING: usize = 1024;

/// The validated boot device tree backed by owned bytes materialized before trap setup.
pub(crate) struct BootDeviceTree {
    source_range: PhysAddrRange,
    source: Vec<u8>,
    destination: PhysAddrRange,
}

impl BootDeviceTree {
    /// Materializes the boot FDT selected by entry arguments and build config.
    ///
    /// # Safety
    ///
    /// Must be called only during pre-trap coldboot after heap initialization.
    /// The selected FDT must remain readable and unchanged during this call,
    /// its memory/device ranges must match the hardware, and the destination
    /// range must be exclusive writable RAM outside live Rust allocations.
    pub(crate) unsafe fn from_boot_args(
        incoming_fdt: PhysAddr,
        embedded_fdt: Option<PhysAddr>,
        output_range: Option<PhysAddrRange>,
    ) -> Result<Self> {
        let (source_address, bytes) = match embedded_fdt {
            // SAFETY: `embedded_fdt` points to an immutable embedded FDT in the linked image.
            Some(address) => (address, unsafe { read_linked_fdt(address)? }),
            // SAFETY: Entry supplies a readable immutable external FDT at `incoming_fdt`.
            None => (incoming_fdt, unsafe { read_external_fdt(incoming_fdt)? }),
        };
        let destination = match output_range {
            Some(range) => range,
            None => {
                let incoming_size = if embedded_fdt.is_some() {
                    // SAFETY: Entry supplies a readable incoming FDT header at `incoming_fdt`.
                    unsafe { read_external_fdt_size(incoming_fdt)? }
                } else {
                    bytes.len()
                };
                let capacity = incoming_size
                    .checked_add(RUSTSBI_FDT_PADDING)
                    .ok_or(Error::InvalidAddress)?;
                PhysAddrRange::from_start_len(incoming_fdt, capacity)?
            }
        };
        if destination.start().as_usize() == 0 || destination.size() < format::HEADER_SIZE {
            return Err(Error::InvalidParam);
        }
        u32::try_from(destination.size()).map_err(|_| Error::InvalidAddress)?;

        let source_range = PhysAddrRange::from_start_len(source_address, bytes.len())?;
        let source = fdt_patch::parser_copy_if_needed(&bytes)
            .map_err(map_fdt_error)?
            .unwrap_or(bytes);
        let fdt = Fdt::new(&source).map_err(|_| Error::InvalidParam)?;
        fdt.find_node("/").ok_or(Error::InvalidParam)?;
        Ok(Self {
            source_range,
            source,
            destination,
        })
    }

    pub(crate) fn source_range(&self) -> PhysAddrRange {
        self.source_range
    }

    pub(crate) fn destination_range(&self) -> PhysAddrRange {
        self.destination
    }

    /// Borrows a read-only view of the validated boot device tree.
    pub(crate) fn view(&self) -> DeviceTreeView<'_> {
        DeviceTreeView::new(
            Fdt::new(&self.source).expect("a validated FDT remains parseable"),
            &self.source,
        )
    }

    /// Checks that the outgoing FDT destination lies inside RAM and does not
    /// collide with firmware, the next-stage entry point, or dynamic handoff data.
    pub(crate) fn validate_destination(
        &self,
        firmware: PhysAddrRange,
        next_stage_entry: PhysAddr,
        dynamic_info_range: Option<PhysAddrRange>,
        ram: &[PhysAddrRange],
    ) -> Result<()> {
        if firmware.overlaps(self.destination)
            || self.destination.contains_address(next_stage_entry)
            || dynamic_info_range.is_some_and(|range| self.destination.overlaps(range))
        {
            return Err(Error::Denied);
        }
        if !ram.iter().any(|range| range.contains(self.destination)) {
            return Err(Error::Failed);
        }
        Ok(())
    }

    /// Extracts enabled RAM banks and reserved memory ranges from the FDT.
    pub(crate) fn memory_ranges(&self) -> Result<(Vec<PhysAddrRange>, Vec<PhysAddrRange>)> {
        let view = self.view();
        let mut ram = Vec::new();
        for node in view.root().children().filter(|node| {
            node.name.split('@').next() == Some("memory") && DeviceTreeView::node_is_enabled(*node)
        }) {
            record_memory_node(&mut ram, node)?;
        }
        if ram.is_empty() {
            return Err(Error::Failed);
        }

        let mut reserved = Vec::new();
        for entry in format::Layout::parse(&self.source)
            .map_err(map_fdt_error)?
            .reservations
            .chunks_exact(format::RESERVATION_ENTRY_SIZE)
        {
            let (address, size) = entry.split_at(size_of::<u64>());
            record_nonempty_range(&mut reserved, decode_be_u64(address)?, decode_be_u64(size)?)?;
        }
        if let Some(node) = view.find_enabled_node("/reserved-memory") {
            for child in node
                .children()
                .filter(|child| DeviceTreeView::node_is_enabled(*child))
            {
                if child.property("reg").is_none() {
                    continue;
                }
                record_memory_node(&mut reserved, child)?;
            }
        }
        Ok((ram, reserved))
    }

    /// Extracts enabled `/reserved-memory` ranges marked `no-map` from the FDT.
    pub(crate) fn no_map_reserved_ranges(&self) -> Result<Vec<PhysAddrRange>> {
        let view = self.view();
        let mut ranges = Vec::new();
        if let Some(node) = view.find_enabled_node("/reserved-memory") {
            for child in node
                .children()
                .filter(|child| DeviceTreeView::node_is_enabled(*child))
            {
                if child.property("reg").is_none() || child.property("no-map").is_none() {
                    continue;
                }
                record_memory_node(&mut ranges, child)?;
            }
        }
        Ok(ranges)
    }

    /// Reports whether the next-stage DTB needs a `no-map` reservation for `firmware`.
    ///
    /// Returns [`Error::InvalidParam`] if an existing `/reserved-memory` node overlaps
    /// `firmware` without `no-map`, which would leave firmware mapped or create an overlap.
    fn needs_firmware_reservation(&self, firmware: PhysAddrRange) -> Result<bool> {
        let view = self.view();
        let Some(node) = view.find_enabled_node("/reserved-memory") else {
            return Ok(true);
        };
        let mut ranges = Vec::new();
        let mut covered = false;
        for child in node
            .children()
            .filter(|child| DeviceTreeView::node_is_enabled(*child))
        {
            if child.property("reg").is_none() {
                continue;
            }
            ranges.clear();
            record_memory_node(&mut ranges, child)?;
            let has_no_map = child.property("no-map").is_some();
            for range in ranges.iter().copied() {
                if !has_no_map && range.overlaps(firmware) {
                    return Err(Error::InvalidParam);
                }
                covered |= has_no_map && range.contains(firmware);
            }
        }
        Ok(!covered)
    }

    /// Discovers memory-mapped ROM/flash regions reachable at CPU physical addresses.
    pub(crate) fn mapped_rom(&self) -> Result<Vec<PhysAddrRange>> {
        let view = self.view();
        let mut ranges = Vec::new();
        let mut physical_depth = 1;
        view.try_for_each_enabled_node(|node, _, path| {
            let depth = path.len() - 1;
            if depth == 0 || depth > physical_depth {
                return Ok(());
            }
            // Children inherit CPU physical addresses only across an identity bus.
            let identity = node.property("ranges").is_some_and(|p| p.value.is_empty());
            physical_depth = depth + usize::from(identity);
            if !node.compatible().is_some_and(|list| {
                list.all()
                    .any(|item| matches!(item, "cfi-flash" | "jedec-flash" | "mtd-rom"))
            }) {
                return Ok(());
            }
            for reg in node.raw_reg().into_iter().flatten() {
                if reg.address.is_empty() || reg.size.is_empty() {
                    break;
                }
                if let Ok(range) = decode_raw_reg_range(reg.address, reg.size) {
                    ranges.push(range);
                }
            }
            Ok(())
        })?;
        Ok(ranges)
    }

    /// Writes the patched device tree into the handoff destination.
    pub(crate) fn write_next_stage_fdt(
        self,
        firmware: PhysAddrRange,
        hidden_node_paths: &[&str],
    ) -> Result<PhysAddr> {
        let reservation = self
            .needs_firmware_reservation(firmware)?
            .then_some(Reservation::new(
                firmware.start().as_u64(),
                firmware.size() as u64,
            ));
        let Self {
            source_range: _,
            source,
            destination,
        } = self;
        let capacity = destination.size();
        let mut rewritten = fdt_patch::prepare_next_stage(source, reservation, hidden_node_paths)
            .map_err(map_fdt_error)?;
        if rewritten.len() > capacity {
            return Err(Error::Failed);
        }
        fdt_patch::set_total_size(&mut rewritten, capacity).map_err(map_fdt_error)?;
        // SAFETY: Construction guarantees exclusive writable RAM covering `destination`.
        unsafe { write_destination(destination, &rewritten) };
        Ok(destination.start())
    }
}

fn fdt_total_size(header_bytes: &[u8]) -> Result<usize> {
    let header = format::Header::parse(header_bytes).map_err(map_fdt_error)?;
    if header.magic != format::MAGIC
        || header.version != format::SUPPORTED_VERSION
        || header.last_comp_version > header.version
    {
        return Err(Error::InvalidParam);
    }
    let total_size = usize::try_from(header.total_size).map_err(|_| Error::InvalidAddress)?;
    if total_size < format::HEADER_SIZE {
        return Err(Error::InvalidParam);
    }
    Ok(total_size)
}

unsafe fn read_external_fdt_size(address: PhysAddr) -> Result<usize> {
    let base = address.as_usize();
    if base == 0 {
        return Err(Error::InvalidParam);
    }
    PhysAddrRange::from_start_len(address, format::HEADER_SIZE)?;
    let mut header = [0u8; format::HEADER_SIZE];
    for (offset, byte) in header.iter_mut().enumerate() {
        // SAFETY: Caller guarantees a readable immutable external FDT header at `address`.
        *byte = unsafe { read_external_byte(base + offset) };
    }
    fdt_total_size(&header)
}

unsafe fn read_external_fdt(address: PhysAddr) -> Result<Vec<u8>> {
    // SAFETY: Caller guarantees a readable immutable external FDT at `address`.
    let total_size = unsafe { read_external_fdt_size(address)? };
    PhysAddrRange::from_start_len(address, total_size)?;
    let base = address.as_usize();
    let mut bytes = Vec::with_capacity(total_size);
    for offset in 0..total_size {
        // SAFETY: `total_size` bounds every byte within the validated immutable external FDT.
        bytes.push(unsafe { read_external_byte(base + offset) });
    }
    Ok(bytes)
}

unsafe fn read_linked_fdt(address: PhysAddr) -> Result<Vec<u8>> {
    let firmware = LinkedImage::current()?.range();
    let header = PhysAddrRange::from_start_len(address, format::HEADER_SIZE)?;
    if !firmware.contains(header) {
        return Err(Error::Denied);
    }
    // SAFETY: Caller supplies an immutable embedded FDT static inside `firmware`.
    let header_bytes = unsafe {
        core::slice::from_raw_parts(address.as_usize() as *const u8, format::HEADER_SIZE)
    };
    let total_size = fdt_total_size(header_bytes)?;
    let complete_fdt = PhysAddrRange::from_start_len(address, total_size)?;
    if !firmware.contains(complete_fdt) {
        return Err(Error::Denied);
    }
    // SAFETY: `complete_fdt` is bounded within `firmware` and immutable for the boot lifetime.
    Ok(
        unsafe { core::slice::from_raw_parts(address.as_usize() as *const u8, total_size) }
            .to_vec(),
    )
}

unsafe fn write_destination(destination: PhysAddrRange, bytes: &[u8]) {
    let capacity = destination.size();
    debug_assert!(bytes.len() <= capacity);
    let base = destination.start().as_usize();
    for (offset, byte) in bytes.iter().copied().enumerate() {
        // SAFETY: Caller guarantees exclusive writable RAM covering `destination`.
        unsafe { write_external_byte(base + offset, byte) };
    }
    for offset in bytes.len()..capacity {
        // SAFETY: Same exclusive writable destination range for zero padding.
        unsafe { write_external_byte(base + offset, 0) };
    }
}

fn record_memory_node(ranges: &mut Vec<PhysAddrRange>, node: FdtNode<'_, '_>) -> Result<()> {
    for reg in node.raw_reg().ok_or(Error::InvalidParam)? {
        record_nonempty_range(
            ranges,
            decode_be_u64(reg.address)?,
            decode_be_u64(reg.size)?,
        )?;
    }
    Ok(())
}

fn record_nonempty_range(ranges: &mut Vec<PhysAddrRange>, start: u64, size: u64) -> Result<()> {
    if size != 0 {
        let end = start.checked_add(size).ok_or(Error::InvalidAddress)?;
        ranges.push(PhysAddrRange::new(
            PhysAddr::try_from(start)?,
            PhysAddr::try_from(end)?,
        )?);
    }
    Ok(())
}
