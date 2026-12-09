//! Bouffalo Lab BL808 UART.
//!
//! # References
//!
//! - Hardware manual: [BL808 Reference Manual v1.3](https://github.com/bouffalolab/bl_docs/blob/665e7daa84b498a767e656f458f26aca3be4fd45/BL808_RM/en/BL808_RM_en_1.3.pdf),
//!   UART chapter — register layout and FIFO count fields.

use core::mem::{align_of, size_of};
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
    memory::MmioRegion,
};

use super::ConsoleDevice;

/// BL808 UART register offsets.
#[repr(usize)]
#[derive(Clone, Copy)]
enum Register {
    FifoConfig1 = 0x84,
    TxData = 0x88,
    RxData = 0x8c,
}

impl Register {
    const fn offset(self) -> usize {
        self as usize
    }
}

const SPAN: usize = Register::RxData.offset() + size_of::<u32>();

/// Encoded transmit and receive FIFO counts from the FIFO configuration register.
struct FifoCounts(u32);

impl FifoCounts {
    const COUNT_MASK: u32 = 0x3f;
    const RX_COUNT_SHIFT: u32 = 8;

    fn tx_available_count(&self) -> usize {
        (self.0 & Self::COUNT_MASK) as usize
    }

    fn rx_available_count(&self) -> usize {
        ((self.0 >> Self::RX_COUNT_SHIFT) & Self::COUNT_MASK) as usize
    }
}

/// A BL808 UART bound to an acquired register window.
pub(super) struct Bl808Uart {
    registers: MmioRegion,
}

impl Bl808Uart {
    /// Parses and acquires the BL808 UART register window.
    pub(super) fn init(fdt: &DeviceTreeView<'_>, node: FdtNode<'_, '_>) -> Result<Self> {
        let registers = fdt.reg(node)?.subrange(0, SPAN)?;
        if !registers.has_aligned_bounds(align_of::<u32>()) {
            return Err(Error::InvalidParam);
        }
        Ok(Self {
            registers: MmioRegion::acquire(registers)?,
        })
    }

    fn fifo_counts(&self) -> Result<FifoCounts> {
        Ok(FifoCounts(
            self.registers.read(Register::FifoConfig1.offset())?,
        ))
    }

    fn read_u8(&self, reg: Register) -> Result<u8> {
        self.registers.read(reg.offset())
    }

    fn write_u8(&self, reg: Register, value: u8) -> Result<()> {
        self.registers.write(reg.offset(), value)
    }
}

impl ConsoleDevice for Bl808Uart {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let available_count = self.fifo_counts()?.rx_available_count();
        if available_count == 0 {
            return Ok(0);
        }
        let len = core::cmp::min(available_count, buf.len());
        for byte in buf.iter_mut().take(len) {
            *byte = self.read_u8(Register::RxData)?;
        }
        Ok(len)
    }

    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        let mut count = 0;
        for &byte in buf {
            if self.fifo_counts()?.tx_available_count() == 0 {
                break;
            }
            count += 1;
            self.write_u8(Register::TxData, byte)?;
        }
        Ok(count)
    }
}
