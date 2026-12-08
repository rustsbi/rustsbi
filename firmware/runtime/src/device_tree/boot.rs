//! Boot-time ownership, validation, and next-stage handoff of the firmware FDT.

use alloc::vec::Vec;
use core::mem::size_of;
use fdt::{Fdt, node::FdtNode};
use fdt_patch::{Reservation, format};

use super::{DeviceTreeView, decode_be_u64, decode_raw_reg_range, map_fdt_error};
use crate::{
    Error, Result,
    memory::{LinkedImage, PhysAddr, PhysAddrRange, write_external_byte},
};

const RUSTSBI_FDT_PADDING: usize = 1024;

/// The validated boot device tree referencing its immutable entry buffer.
pub(crate) struct BootDeviceTree {
    source_range: PhysAddrRange,
    parser_copy: Option<Vec<u8>>,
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
        let source_address = embedded_fdt.unwrap_or(incoming_fdt);
        if source_address != incoming_fdt {
            // SAFETY: The caller supplies a readable, immutable FDT at the selected address.
            unsafe { validate_linked_fdt(source_address)? };
        }
        let destination = match output_range {
            Some(range) => range,
            // SAFETY: Without an explicit destination, entry requires incoming FDT + 1024 B.
            None => unsafe { default_in_place_destination(incoming_fdt)? },
        };
        // SAFETY: Caller guarantees immutable source and exclusive writable destination.
        unsafe { Self::from_raw(source_address, destination) }
    }

    unsafe fn from_raw(address: PhysAddr, destination: PhysAddrRange) -> Result<Self> {
        if destination.start().as_usize() == 0 || destination.size() < format::HEADER_SIZE {
            return Err(Error::InvalidArgs);
        }
        u32::try_from(destination.size()).map_err(|_| Error::Overflow)?;
        // SAFETY: Caller guarantees pre-trap entry pointer validity and immutability.
        let source = unsafe { read_raw_fdt(address)? };
        let source_range = PhysAddrRange::from_start_len(address, source.len())?;
        let parser_copy = fdt_patch::parser_copy_if_needed(source).map_err(map_fdt_error)?;
        let fdt =
            Fdt::new(parser_copy.as_deref().unwrap_or(source)).map_err(|_| Error::InvalidArgs)?;
        fdt.find_node("/").ok_or(Error::InvalidArgs)?;
        Ok(Self {
            source_range,
            parser_copy,
            destination,
        })
    }

    pub(crate) fn source_range(&self) -> PhysAddrRange {
        self.source_range
    }

    fn source_bytes(&self) -> &[u8] {
        // SAFETY: `from_raw` guarantees `self.source_range` remains readable
        // and unchanged while `self` is alive.
        unsafe {
            core::slice::from_raw_parts(
                self.source_range.start().as_usize() as *const u8,
                self.source_range.size(),
            )
        }
    }

    fn parser_source(&self) -> &[u8] {
        self.parser_copy
            .as_deref()
            .unwrap_or_else(|| self.source_bytes())
    }

    /// Borrows a read-only view of the validated boot device tree.
    pub(crate) fn view(&self) -> DeviceTreeView<'_> {
        let source = self.parser_source();
        DeviceTreeView::new(
            Fdt::new(source).expect("a validated FDT remains parseable"),
            source,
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
            return Err(Error::AccessDenied);
        }
        if !ram.iter().any(|range| range.contains(self.destination)) {
            return Err(Error::NotEnoughResources);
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
            return Err(Error::NotEnoughResources);
        }

        let mut reserved = Vec::new();
        for entry in format::Layout::parse(self.source_bytes())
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
        firmware_reservation: Option<PhysAddrRange>,
        hidden_node_paths: &[&str],
    ) -> Result<PhysAddr> {
        let Self {
            source_range,
            parser_copy,
            destination,
        } = self;
        drop(parser_copy);
        let destination_start = destination.start();
        let capacity = destination.size();
        // SAFETY: `from_raw` guarantees `source_range` remains readable until destination writes.
        let owned_source = unsafe {
            core::slice::from_raw_parts(
                source_range.start().as_usize() as *const u8,
                source_range.size(),
            )
        }
        .to_vec();
        let reservation = firmware_reservation
            .map(|range| Reservation::new(range.start().as_u64(), range.size() as u64));
        let mut rewritten =
            fdt_patch::prepare_next_stage(owned_source, reservation, hidden_node_paths)
                .map_err(map_fdt_error)?;
        if rewritten.len() > capacity {
            return Err(Error::NotEnoughResources);
        }
        fdt_patch::set_total_size(&mut rewritten, capacity).map_err(map_fdt_error)?;
        // SAFETY: Construction guarantees exclusive writable RAM covering `destination`.
        unsafe { write_destination(destination, &rewritten) };
        Ok(destination_start)
    }
}

unsafe fn read_raw_fdt<'a>(address: PhysAddr) -> Result<&'a [u8]> {
    let source = address.as_usize() as *const u8;
    if source.is_null() {
        return Err(Error::InvalidArgs);
    }
    let fdt = unsafe { Fdt::from_ptr(source) }.map_err(|_| Error::InvalidArgs)?;
    Ok(unsafe { core::slice::from_raw_parts(source, fdt.total_size()) })
}

unsafe fn default_in_place_destination(address: PhysAddr) -> Result<PhysAddrRange> {
    let size = unsafe { read_raw_fdt(address)? }.len();
    let capacity = size
        .checked_add(RUSTSBI_FDT_PADDING)
        .ok_or(Error::Overflow)?;
    PhysAddrRange::from_start_len(address, capacity)
}

unsafe fn validate_linked_fdt(address: PhysAddr) -> Result<()> {
    let firmware = LinkedImage::current()?.range();
    let header = PhysAddrRange::from_start_len(address, format::HEADER_SIZE)?;
    if !firmware.contains(header) {
        return Err(Error::AccessDenied);
    }
    let header_bytes = unsafe {
        core::slice::from_raw_parts(address.as_usize() as *const u8, format::HEADER_SIZE)
    };
    let total_size = format::Header::parse(header_bytes)
        .map_err(map_fdt_error)?
        .total_size as usize;
    let complete_fdt = PhysAddrRange::from_start_len(address, total_size)?;
    if firmware.contains(complete_fdt) {
        Ok(())
    } else {
        Err(Error::AccessDenied)
    }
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
    for reg in node.raw_reg().ok_or(Error::InvalidArgs)? {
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
        let end = start.checked_add(size).ok_or(Error::Overflow)?;
        ranges.push(PhysAddrRange::new(
            PhysAddr::try_from(start)?,
            PhysAddr::try_from(end)?,
        )?);
    }
    Ok(())
}
