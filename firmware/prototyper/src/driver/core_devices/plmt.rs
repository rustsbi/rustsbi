//! Andes PLMT timer with `MTIME` at offset 0 and per-hart `MTIMECMP` at offset 8.

use core::mem::{align_of, size_of};
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
    hart::HartId,
    memory::{MmioRegion, RegRange, io_barrier},
    soc::{Soc, allwinner::AllwinnerV821Soc},
    timer::TimerDevice,
};

/// The PLMT compatible string.
pub(super) const COMPATIBLE: &str = "andestech,plmt0";

const COMPARE_BASE: usize = 0x8;
// Each hart's 64-bit compare value spans two 32-bit words.
const COMPARE_STRIDE: usize = 0x8;
const PLMT_CLOCK_ENABLE: u32 = 1 << 31;

/// Parsed PLMT registers and optional SoC clock gate before MMIO acquisition.
pub(super) struct Desc {
    registers: RegRange,
    clock_gate: Option<RegRange>,
}

/// Parses one PLMT node and attaches any SoC-specific clock-gate register.
pub(super) fn describe(fdt: &DeviceTreeView<'_>, node: FdtNode<'_, '_>) -> Result<Desc> {
    let registers = fdt.reg(node)?;
    let clock_gate = AllwinnerV821Soc::detect(fdt)?.map(AllwinnerV821Soc::plmt_clock_control);
    Ok(Desc {
        registers,
        clock_gate,
    })
}

#[repr(usize)]
#[derive(Clone, Copy)]
enum Register {
    CounterLow = 0x0,
    CounterHigh = 0x4,
}

impl Register {
    const fn offset(self) -> usize {
        self as usize
    }
}

/// An Andes PLMT machine timer.
pub(super) struct Plmt {
    registers: MmioRegion,
}

impl Plmt {
    /// Enables any platform clock gate, then acquires the counter and comparator windows.
    pub(super) fn init(description: Desc) -> Result<Self> {
        let size = HartId::raw_id_limit()?
            .checked_mul(COMPARE_STRIDE)
            .and_then(|size| size.checked_add(COMPARE_BASE))
            .ok_or(Error::InvalidAddress)?;
        let registers = description.registers.subrange(0, size)?;
        if !registers.has_aligned_bounds(align_of::<u64>()) {
            return Err(Error::InvalidParam);
        }
        if let Some(clock_gate) = description.clock_gate {
            let clock = MmioRegion::acquire(clock_gate)?;
            let value = u32::from_le(clock.read::<u32>(0)?);
            clock.write(0, (value | PLMT_CLOCK_ENABLE).to_le())?;
            io_barrier();
        }
        Ok(Self {
            registers: MmioRegion::acquire(registers)?,
        })
    }

    #[inline(always)]
    fn read_register(&self, register: Register) -> Result<u32> {
        self.registers
            .read::<u32>(register.offset())
            .map(u32::from_le)
    }

    #[inline(always)]
    fn write_compare_word(&self, offset: usize, value: u32) -> Result<()> {
        self.registers.write(offset, value.to_le())
    }
}

impl TimerDevice for Plmt {
    /// Reads `MTIME` with a consistent high/low snapshot.
    fn read_time(&self) -> Result<Option<u64>> {
        loop {
            let high = self.read_register(Register::CounterHigh)?;
            let low = self.read_register(Register::CounterLow)?;
            // Re-read the high word to detect a carry between the two halves.
            if high == self.read_register(Register::CounterHigh)? {
                return Ok(Some((u64::from(high) << 32) | u64::from(low)));
            }
        }
    }

    fn set_compare(&self, hart: HartId, value: u64) -> Result<()> {
        // Initialization checked the window through the highest enabled hart.
        let low_offset = COMPARE_BASE + hart.raw() * COMPARE_STRIDE;
        let high_offset = low_offset + size_of::<u32>();
        // Raise the low word first to prevent an early interrupt while the
        // high and low halves of the new compare value are installed.
        self.write_compare_word(low_offset, u32::MAX)?;
        self.write_compare_word(high_offset, (value >> 32) as u32)?;
        self.write_compare_word(low_offset, value as u32)?;
        io_barrier();
        Ok(())
    }
}
