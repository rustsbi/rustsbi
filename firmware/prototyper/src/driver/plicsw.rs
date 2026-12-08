//! An Allwinner PLICSW with an 8-by-8 source/target interrupt matrix.

use core::mem::{align_of, size_of};
use runtime::{
    Error, Result,
    hart::HartId,
    ipi::{Acknowledge, IpiDevice, Software},
    memory::{MmioRegion, RegRange, io_barrier},
};

/// The PLICSW compatible string.
pub(crate) const COMPATIBLE: &str = "allwinner,sun300i-plicsw";

/// Number of source and target entries in each PLICSW matrix dimension.
const MATRIX_WIDTH: usize = 8;
const PENDING_OFFSET: usize = 0x1000;
const ENABLE_OFFSET: usize = 0x2000;
const ENABLE_STRIDE: usize = 0x80;
const CONTEXT_OFFSET: usize = 0x20_0000;
const CONTEXT_STRIDE: usize = 0x1000;
const CLAIM_COMPLETE_OFFSET: usize = size_of::<u32>();
// Bit 0 of each source's eight-target group enables one target.
// Shifting the mask by the hart index selects that target.
const ALL_SOURCES_ENABLE_MASK: u32 = 0x0101_0101;

/// A PLICSW software-IPI controller.
pub(crate) struct PlicSw {
    registers: MmioRegion,
}

impl PlicSw {
    /// Acquires and configures the PLICSW source/target matrix.
    pub(crate) fn init(registers: RegRange) -> Result<Self> {
        let raw_id_limit = HartId::raw_id_limit()?;
        if raw_id_limit > MATRIX_WIDTH || !registers.has_aligned_bounds(align_of::<u32>()) {
            return Err(Error::InvalidArgs);
        }
        let registers = MmioRegion::acquire(
            registers.subrange(0, CONTEXT_OFFSET + CONTEXT_STRIDE * raw_id_limit)?,
        )?;
        let device = Self { registers };
        for source in 1..=MATRIX_WIDTH * raw_id_limit {
            device.write_word(Self::priority_offset(source), 1)?;
        }
        for hart in 0..raw_id_limit {
            let enabled = ALL_SOURCES_ENABLE_MASK << hart;
            device.write_word(Self::enable_offset(hart, 0), enabled)?;
            device.write_word(Self::enable_offset(hart, 1), enabled)?;
            device.write_word(Self::threshold_offset(hart), 0)?;
        }
        io_barrier();
        Ok(device)
    }

    const fn priority_offset(source: usize) -> usize {
        size_of::<u32>() * source
    }

    const fn pending_offset(word: usize) -> usize {
        PENDING_OFFSET + size_of::<u32>() * word
    }

    const fn enable_offset(hart: usize, word: usize) -> usize {
        ENABLE_OFFSET + ENABLE_STRIDE * hart + size_of::<u32>() * word
    }

    const fn threshold_offset(hart: usize) -> usize {
        CONTEXT_OFFSET + CONTEXT_STRIDE * hart
    }

    const fn claim_offset(hart: usize) -> usize {
        CONTEXT_OFFSET + CONTEXT_STRIDE * hart + CLAIM_COMPLETE_OFFSET
    }

    fn read_word(&self, offset: usize) -> Result<u32> {
        self.registers.read::<u32>(offset).map(u32::from_le)
    }

    fn write_word(&self, offset: usize, value: u32) -> Result<()> {
        self.registers.write(offset, value.to_le())
    }
}

impl Acknowledge<Software> for PlicSw {
    fn acknowledge(&self, _: &()) -> Result<bool> {
        let hart = HartId::current()?.raw();
        let offset = Self::claim_offset(hart);
        let source = self.read_word(offset).map_err(|_| Error::IoError)?;
        if source != 0 {
            self.write_word(offset, source)
                .map_err(|_| Error::IoError)?;
        }
        io_barrier();
        Ok(true)
    }
}

impl IpiDevice<Software> for PlicSw {
    fn send_ipi(&self, hart: HartId) -> Result<()> {
        let source = HartId::current()?.raw();
        let target = hart.raw();
        // The current hart owns the source row; the bit selects its target.
        let bit = MATRIX_WIDTH * source + target;
        io_barrier();
        self.write_word(
            Self::pending_offset(bit / u32::BITS as usize),
            1u32 << (bit % u32::BITS as usize),
        )
        .map_err(|_| Error::IoError)?;
        io_barrier();
        Ok(())
    }
}
