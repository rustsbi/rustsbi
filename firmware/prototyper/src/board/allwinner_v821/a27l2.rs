//! V821 A27L2 cache-maintenance driver combining Andes L1 CCTL CSRs and L2 MMIO.
//!
//! # References
//!
//! - Vendor implementation: [V821 SPL cache support](https://github.com/sam-yangjj/tina-v821-v1.3-brandy/blob/34809037526678ccda1720cb4b4ec7ee32272c38/brandy-2.0/spl/arch/riscv/cpu/ads_rv32/mmu.c)
//!   — A27L2 MMIO layout, command encodings, cache-line size, and initialization bits.

use runtime::{
    Error, Result,
    boot::DeviceTreeView,
    memory::{MmioRegion, PhysAddr, PhysAddrRange, RegRange, SupervisorRam, io_barrier},
    soc::andes::{AndesCctl, CacheLineOperation as L1Operation},
    timer,
};

use crate::devicetree::{find_unique, is_compatible, u32_property};

const COMPATIBLE: &str = "cache";
const CACHE_LEVEL: u32 = 2;

const L2_CONTROL_INIT_MASK: u32 = (1 << 13) | (1 << 10) | 1;
const CACHE_LINE_SIZE: usize = AndesCctl::LINE_SIZE;
const LARGE_FLUSH_THRESHOLD: usize = 128 * 1024;
const COMMAND_TIMEOUT_TICKS: u32 = 4_000_000;
const STATUS_STATE_MASK: u32 = 0xf;
const STATUS_BUSY: u32 = 1;

/// Parses the single enabled A27L2 cache node.
pub(super) fn describe(fdt: &DeviceTreeView<'_>) -> Result<Option<RegRange>> {
    find_unique(fdt, |node, _| {
        if !is_compatible(node, &[COMPATIBLE])
            || u32_property(node, "cache-level") != Some(CACHE_LEVEL)
        {
            return Ok(None);
        }
        fdt.reg(node).map(Some)
    })
}

#[repr(usize)]
#[derive(Clone, Copy)]
enum CacheRegister {
    Control = 0x08,
    Command = 0x40,
    LineAddress = 0x48,
    Status = 0x80,
}

impl CacheRegister {
    const fn offset(self) -> usize {
        self as usize
    }
}

struct CacheRegisters(MmioRegion);

impl CacheRegisters {
    fn acquire(range: RegRange) -> Result<Self> {
        Ok(Self(MmioRegion::acquire(range)?))
    }

    fn read(&self, register: CacheRegister) -> Result<u32> {
        self.0.read::<u32>(register.offset()).map(u32::from_le)
    }

    fn write(&self, register: CacheRegister, value: u32) -> Result<()> {
        self.0.write(register.offset(), value.to_le())
    }
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum L2Command {
    InvalidateLine = 8,
    WriteBackLine = 9,
    WriteBackAndInvalidateLine = 10,
    WriteBackAndInvalidateAll = 0x12,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RangeOperation {
    WriteBack,
    Invalidate,
}

/// The A27L2 cache-maintenance driver combining Andes L1 CCTL CSRs and L2 MMIO.
pub(crate) struct A27L2Cache {
    cctl: AndesCctl,
    registers: CacheRegisters,
}

impl A27L2Cache {
    pub(super) fn init(cctl: AndesCctl, registers: RegRange) -> Result<Self> {
        let registers = CacheRegisters::acquire(registers)?;
        let value = registers.read(CacheRegister::Control)?;
        registers.write(CacheRegister::Control, value | L2_CONTROL_INIT_MASK)?;
        io_barrier();
        Ok(Self { cctl, registers })
    }

    pub(crate) fn flush_all(&self) -> Result<()> {
        self.cctl.write_back_and_invalidate_all();
        self.l2_command(L2Command::WriteBackAndInvalidateAll)
    }

    pub(crate) fn write_back_range(&self, start: PhysAddr, length: usize) -> Result<()> {
        self.maintain_range(start, length, RangeOperation::WriteBack)
    }

    pub(crate) fn invalidate_range(&self, start: PhysAddr, length: usize) -> Result<()> {
        self.maintain_range(start, length, RangeOperation::Invalidate)
    }

    fn maintain_range(
        &self,
        start: PhysAddr,
        length: usize,
        operation: RangeOperation,
    ) -> Result<()> {
        if length == 0 {
            return Ok(());
        }
        let end = start.checked_add(length).ok_or(Error::InvalidAddress)?;
        let first = start
            .checked_align_down(CACHE_LINE_SIZE)
            .expect("cache line size is nonzero");
        let last = end
            .checked_add(CACHE_LINE_SIZE - 1)
            .and_then(|rounded| rounded.checked_align_down(CACHE_LINE_SIZE))
            .ok_or(Error::InvalidAddress)?;
        let ram = SupervisorRam::validate(PhysAddrRange::new(first, last)?)?;
        if operation == RangeOperation::WriteBack && length >= LARGE_FLUSH_THRESHOLD {
            return self.flush_all();
        }

        // Check the highest cache-line start before modifying L1 cache state.
        u32::try_from(last.as_u64() - CACHE_LINE_SIZE as u64).map_err(|_| Error::InvalidParam)?;

        let total_bytes = ram.range().size();
        let mut offset = 0;
        while offset < total_bytes {
            let line = ram.slice(offset, CACHE_LINE_SIZE)?;
            let line_start = line.range().start();
            let line_end = line.range().end();
            let line_address = line_start.as_u64() as u32;
            let partial = line_start < start || line_end > end;
            let (l1_operation, l2_command) = match (operation, partial) {
                (RangeOperation::WriteBack, _) => {
                    (L1Operation::WriteBack, L2Command::WriteBackLine)
                }
                (RangeOperation::Invalidate, true) => (
                    L1Operation::WriteBackAndInvalidate,
                    L2Command::WriteBackAndInvalidateLine,
                ),
                (RangeOperation::Invalidate, false) => {
                    (L1Operation::Invalidate, L2Command::InvalidateLine)
                }
            };
            self.cctl.maintain_line(line, l1_operation)?;
            self.registers
                .write(CacheRegister::LineAddress, line_address)?;
            self.l2_command(l2_command)?;
            offset += CACHE_LINE_SIZE;
        }
        Ok(())
    }

    fn l2_command(&self, command: L2Command) -> Result<()> {
        io_barrier();
        self.registers
            .write(CacheRegister::Command, command as u32)?;
        let read_time = || timer::now()?.map(|value| value as u32).ok_or(Error::Failed);
        let start = read_time()?;
        loop {
            match self.registers.read(CacheRegister::Status)? & STATUS_STATE_MASK {
                0 => {
                    io_barrier();
                    return Ok(());
                }
                STATUS_BUSY if read_time()?.wrapping_sub(start) < COMMAND_TIMEOUT_TICKS => {}
                _ => return Err(Error::Timeout),
            }
            core::hint::spin_loop();
        }
    }
}
