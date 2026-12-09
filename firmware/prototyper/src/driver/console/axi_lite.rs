//! Xilinx AXI UART Lite.
//!
//! # References
//!
//! - Hardware manual: [AMD PG142, *AXI UART Lite v2.0 Product Guide*](https://docs.amd.com/v/u/en-US/pg142-axi-uartlite) —
//!   register layout and status/control fields.

use bitflags::bitflags;
use core::mem::{align_of, size_of};
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
    memory::MmioRegion,
};

use super::ConsoleDevice;

/// Register offsets within the UART Lite register map.
#[repr(usize)]
#[derive(Clone, Copy)]
enum Register {
    Rx = 0x00,
    Tx = 0x04,
    Status = 0x08,
}

impl Register {
    const fn offset(self) -> usize {
        self as usize
    }
}

const SPAN: usize = Register::Status.offset() + size_of::<u32>();

bitflags! {
    /// Status bits for the UART Lite receive and transmit FIFOs.
    struct Status: u32 {
        const RX_VALID = 1 << 0;
        const TX_FULL = 1 << 3;
    }
}

/// An AXI UART Lite bound to an acquired register window.
pub(super) struct AxiLiteUart {
    registers: MmioRegion,
}

impl AxiLiteUart {
    /// Parses and acquires the UART Lite register window.
    pub(super) fn init(fdt: &DeviceTreeView<'_>, node: FdtNode<'_, '_>) -> Result<Self> {
        let registers = fdt.reg(node)?.subrange(0, SPAN)?;
        if !registers.has_aligned_bounds(align_of::<u32>()) {
            return Err(Error::InvalidParam);
        }
        Ok(Self {
            registers: MmioRegion::acquire(registers)?,
        })
    }

    fn read_reg(&self, reg: Register) -> Result<u32> {
        self.registers.read(reg.offset())
    }

    fn write_reg(&self, reg: Register, value: u32) -> Result<()> {
        self.registers.write(reg.offset(), value)
    }

    fn status(&self) -> Result<Status> {
        Ok(Status::from_bits_retain(self.read_reg(Register::Status)?))
    }
}

impl ConsoleDevice for AxiLiteUart {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let mut count = 0;
        for byte in buf.iter_mut() {
            if !self.status()?.contains(Status::RX_VALID) {
                break;
            }
            *byte = self.read_reg(Register::Rx)? as u8;
            count += 1;
        }
        Ok(count)
    }

    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        let mut count = 0;
        for &byte in buf {
            if self.status()?.contains(Status::TX_FULL) {
                break;
            }
            self.write_reg(Register::Tx, byte as u32)?;
            count += 1;
        }
        Ok(count)
    }
}
