//! IMSIC interrupt files and the firmware's message sender.
//!
//! Runtime owns claiming and the CSR side of the IMSIC; this module maps the
//! interrupt files described by the device tree and posts messages into them.
//!
//! # References
//!
//! - Specification: [RISC-V AIA 1.0](https://docs.riscv.org/reference/aia/v1.0/IMSIC.html) —
//!   sections 2.1.5, 2.1.8, and 3.6 define MMIO pages, address layout, and
//!   interrupt-file setup.
//! - Devicetree binding:
//!   [IMSIC binding](https://github.com/torvalds/linux/blob/a500db7819c50db59e55f1b4fa1c3baa5a2616f3/Documentation/devicetree/bindings/interrupt-controller/riscv%2Cimsics.yaml) —
//!   property bounds and defaults.

use alloc::{boxed::Box, vec::Vec};
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
    hart::HartId,
    ipi::{self, External, Iid, IpiDevice},
    memory::{MmioRegion, PhysAddr, PhysAddrRange, RegRange},
};

use crate::devicetree::{CpuIntcMap, CpuInterruptSource, u32_property};

/// FDT `compatible` string identifying an IMSIC interrupt controller.
pub(super) const COMPATIBLE: &str = "riscv,imsics";

/// Minor interrupt identity used for firmware-delivered IPIs.
const IPI_IID: Iid = Iid::new(1).expect("BUG: firmware IPI identity must be nonzero");

/// Size of one IMSIC interrupt file.
const IMSIC_FILE_SPAN: usize = 1usize << 12;

/// MMIO offset of `seteipnum_le` in every interrupt file, as specified by AIA 1.0.
const SET_EIPNUM_LE: usize = 0x0;

const SUPERVISOR_EXTERNAL_INTERRUPT_ID: u32 = 9;
const MACHINE_EXTERNAL_INTERRUPT_ID: u32 = 11;
const MAX_GUEST_INDEX_BITS: u32 = 7;
const MAX_HART_INDEX_BITS: u32 = 15;
const MAX_GROUP_INDEX_BITS: u32 = 7;
const MAX_GROUP_INDEX_SHIFT: u32 = 55;
const DEFAULT_GROUP_INDEX_SHIFT: u32 = 24;

/// Parsed machine IMSIC resources before acquisition.
pub(super) struct Desc {
    pub(super) layout: AddressLayout,
    num_iids: u16,
    hart_files: Box<[RegRange]>,
}

impl Desc {
    /// Returns the enclosing physical window covering all machine interrupt files.
    pub(super) fn machine_files_range(&self) -> Option<PhysAddrRange> {
        let end = self.hart_files.iter().copied().map(RegRange::end).max()?;
        PhysAddrRange::new(self.layout.base, end).ok()
    }
}

/// A firmware IPI sender backed by IMSIC interrupt files.
pub(super) struct ImsicIpi {
    iid: Iid,
    files: Box<[MmioRegion]>,
}

impl ImsicIpi {
    /// Probes and publishes Runtime's machine IMSIC configuration, then acquires
    /// one machine interrupt file per hart.
    ///
    /// Returns [`Error::NotSupported`] without acquiring MMIO if the boot hart
    /// does not implement machine AIA CSRs.
    pub(super) fn init(description: Desc) -> Result<Self> {
        ipi::imsic::init(IPI_IID, description.num_iids)?;
        let files = description
            .hart_files
            .iter()
            .copied()
            .map(MmioRegion::acquire)
            .collect::<Result<Vec<_>>>()?
            .into_boxed_slice();
        Ok(Self {
            iid: IPI_IID,
            files,
        })
    }
}

impl IpiDevice<External> for ImsicIpi {
    fn send_ipi(&self, hart: HartId) -> Result<()> {
        let identity = u32::from(self.iid.number()).to_le();
        self.files[hart.index()]
            .write(SET_EIPNUM_LE, identity)
            .map_err(|_| Error::Io)
    }
}

/// Validated address layout of an IMSIC's interrupt files.
#[derive(Clone, Copy)]
pub(crate) struct AddressLayout {
    pub(crate) base: PhysAddr,
    pub(crate) guest_index_bits: u32,
    pub(crate) hart_index_bits: u32,
    pub(crate) group_index_bits: u32,
    pub(crate) group_index_shift: u32,
}

impl AddressLayout {
    fn new(
        base: PhysAddr,
        guest_index_bits: u32,
        hart_index_bits: u32,
        group_index_bits: u32,
        group_index_shift: u32,
    ) -> Result<Self> {
        if guest_index_bits > MAX_GUEST_INDEX_BITS
            || hart_index_bits > MAX_HART_INDEX_BITS
            || group_index_bits > MAX_GROUP_INDEX_BITS
            || group_index_shift > MAX_GROUP_INDEX_SHIFT
        {
            return Err(Error::InvalidParam);
        }

        let file_page_shift = IMSIC_FILE_SPAN.trailing_zeros();
        let hart_index_shift = file_page_shift
            .checked_add(guest_index_bits)
            .ok_or(Error::InvalidAddress)?;
        let hart_index_end = hart_index_shift
            .checked_add(hart_index_bits)
            .ok_or(Error::InvalidAddress)?;
        let group_index_end = group_index_shift
            .checked_add(group_index_bits)
            .ok_or(Error::InvalidAddress)?;
        if hart_index_end > usize::BITS
            || (group_index_bits != 0
                && (group_index_shift < DEFAULT_GROUP_INDEX_SHIFT
                    || group_index_shift < hart_index_end
                    || group_index_end > usize::BITS))
        {
            return Err(Error::InvalidParam);
        }

        Ok(Self {
            base,
            guest_index_bits,
            hart_index_bits,
            group_index_bits,
            group_index_shift,
        })
    }

    fn machine_file_address(&self, hart_index: u32, group_index: u32) -> Option<PhysAddr> {
        let hart_index_shift = IMSIC_FILE_SPAN.trailing_zeros() + self.guest_index_bits;
        let group_offset = if group_index == 0 {
            0
        } else {
            usize::try_from(group_index)
                .ok()?
                .checked_shl(self.group_index_shift)?
        };
        let hart_offset = usize::try_from(hart_index)
            .ok()?
            .checked_shl(hart_index_shift)?;
        self.base
            .checked_add(group_offset)?
            .checked_add(hart_offset)
    }

    /// Maps machine interrupt files into the register ranges that contain them.
    fn map_hart_files(
        &self,
        register_ranges: &[RegRange],
        machine_files: &[MachineInterruptFile],
    ) -> Result<Box<[RegRange]>> {
        let topology_bits = self.hart_index_bits + self.group_index_bits;
        let max_file_count = 1u64 << topology_bits;
        let hart_index_mask = low_bit_mask(self.hart_index_bits);
        let group_index_mask = low_bit_mask(self.group_index_bits);
        let mut hart_files = alloc::vec![None; HartId::count()];

        for machine_file in machine_files {
            if u64::from(machine_file.file_index) >= max_file_count
                || hart_files[machine_file.hart.index()].is_some()
            {
                return Err(Error::InvalidParam);
            }
            let hart_index = machine_file.file_index & hart_index_mask;
            let group_index = (machine_file.file_index >> self.hart_index_bits) & group_index_mask;
            let address = self
                .machine_file_address(hart_index, group_index)
                .ok_or(Error::InvalidAddress)?;
            let target = PhysAddrRange::from_start_len(address, IMSIC_FILE_SPAN)?;
            let containing = register_ranges
                .iter()
                .copied()
                .find(|range| range.contains(target))
                .ok_or(Error::InvalidParam)?;
            let offset = address.as_usize() - containing.start().as_usize();
            let file = containing.subrange(offset, IMSIC_FILE_SPAN)?;
            hart_files[machine_file.hart.index()] = Some(file);
        }

        Ok(hart_files
            .into_iter()
            .map(|file| file.ok_or(Error::InvalidParam))
            .collect::<Result<Vec<_>>>()?
            .into_boxed_slice())
    }
}

/// A machine-external interrupt file selected from `interrupts-extended`.
struct MachineInterruptFile {
    hart: HartId,
    file_index: u32,
}

/// Parses one machine IMSIC node into a description.
pub(super) fn describe(
    fdt: &DeviceTreeView<'_>,
    node: FdtNode<'_, '_>,
    intc_map: &CpuIntcMap,
) -> Result<Option<Desc>> {
    let register_ranges = aligned_regs(fdt, node)?;
    let sources = intc_map.resolve_interrupts_extended(node)?;
    let machine_files = machine_interrupt_files(&sources)?;
    if machine_files.is_empty() {
        return Ok(None);
    }

    let num_iids = u32_property(node, "riscv,num-ids")
        .and_then(|num_iids| u16::try_from(num_iids).ok())
        .ok_or(Error::InvalidParam)?;
    let layout = parse_layout(node, register_ranges[0].start(), &sources)?;
    let hart_files = layout.map_hart_files(&register_ranges, &machine_files)?;
    Ok(Some(Desc {
        layout,
        num_iids,
        hart_files,
    }))
}

/// Parses one supervisor IMSIC node's layout, if the node targets S-mode.
pub(super) fn supervisor_layout(
    fdt: &DeviceTreeView<'_>,
    node: FdtNode<'_, '_>,
    intc_map: &CpuIntcMap,
) -> Result<Option<AddressLayout>> {
    let register_ranges = aligned_regs(fdt, node)?;
    let sources = intc_map.resolve_interrupts_extended(node)?;
    if !sources
        .iter()
        .any(|source| source.interrupt_id == SUPERVISOR_EXTERNAL_INTERRUPT_ID)
    {
        return Ok(None);
    }
    parse_layout(node, register_ranges[0].start(), &sources).map(Some)
}

fn aligned_regs(fdt: &DeviceTreeView<'_>, node: FdtNode<'_, '_>) -> Result<Vec<RegRange>> {
    let register_ranges = fdt.regs(node)?;
    if register_ranges.is_empty()
        || register_ranges
            .iter()
            .any(|range| !range.has_aligned_bounds(IMSIC_FILE_SPAN))
    {
        return Err(Error::InvalidParam);
    }
    Ok(register_ranges)
}

fn parse_layout(
    node: FdtNode<'_, '_>,
    base: PhysAddr,
    sources: &[CpuInterruptSource],
) -> Result<AddressLayout> {
    // Derive the default hart-index width from every `interrupts-extended`
    // entry: disabled CPUs may still own physical interrupt-file slots.
    let file_count = u32::try_from(sources.len()).map_err(|_| Error::InvalidParam)?;
    let default_hart_index_bits = file_count
        .checked_sub(1)
        .map_or(0, |last| u32::BITS - last.leading_zeros());
    let hart_index_bits =
        u32_property(node, "riscv,hart-index-bits").unwrap_or(default_hart_index_bits);
    let group_index_bits = u32_property(node, "riscv,group-index-bits").unwrap_or(0);
    let group_index_shift =
        u32_property(node, "riscv,group-index-shift").unwrap_or(DEFAULT_GROUP_INDEX_SHIFT);
    let guest_index_bits = u32_property(node, "riscv,guest-index-bits").unwrap_or(0);
    AddressLayout::new(
        base,
        guest_index_bits,
        hart_index_bits,
        group_index_bits,
        group_index_shift,
    )
}

/// Collects `interrupts-extended` entries that route Machine External interrupts.
fn machine_interrupt_files(sources: &[CpuInterruptSource]) -> Result<Vec<MachineInterruptFile>> {
    let mut machine_files = Vec::new();

    for source in sources {
        if source.interrupt_id != MACHINE_EXTERNAL_INTERRUPT_ID {
            continue;
        }
        let Some(hart) = source.hart else {
            continue;
        };
        if !source.controller_enabled {
            return Err(Error::InvalidParam);
        }
        machine_files.push(MachineInterruptFile {
            hart,
            file_index: source.index,
        });
    }
    Ok(machine_files)
}

/// Returns a mask with the low `bits` bits set.
const fn low_bit_mask(bits: u32) -> u32 {
    if bits == 0 { 0 } else { (1u32 << bits) - 1 }
}
