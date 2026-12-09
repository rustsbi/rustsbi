//! NS16550-compatible UART with byte- or word-spaced registers.
//!
//! # References
//!
//! - Hardware manual: [Texas Instruments TL16C550D data sheet](https://www.ti.com/lit/ds/symlink/tl16c550d.pdf),
//!   Register Functional Description — register indices and line-status fields.

use bitflags::bitflags;
use core::mem::{align_of, size_of};
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
    memory::MmioRegion,
};

use super::ConsoleDevice;
use crate::devicetree::u32_property;

/// NS16550 register indices.
#[repr(usize)]
#[derive(Clone, Copy)]
enum Register {
    Data = 0,
    LineStatus = 5,
}

impl Register {
    const fn index(self) -> usize {
        self as usize
    }
}

const U8_SPAN: usize = Register::LineStatus.index() + size_of::<u8>();
const U32_SPAN: usize = (Register::LineStatus.index() + 1) * size_of::<u32>();

bitflags! {
    /// 16550 line-status bits for received data and transmitter readiness.
    struct LineStatus: u8 {
        const DATA_READY = 1 << 0;
        const TX_HOLDING_REGISTER_EMPTY = 1 << 5;
    }
}

/// Register stride and access width for a 16550 UART.
#[derive(Clone, Copy)]
enum RegisterWidth {
    Byte,
    Word32,
}

/// An NS16550 UART bound to an acquired register window.
pub(super) struct Uart16550 {
    registers: MmioRegion,
    width: RegisterWidth,
}

impl Uart16550 {
    /// Parses and acquires a 16550 register window if its access properties are supported.
    pub(super) fn try_init(
        fdt: &DeviceTreeView<'_>,
        node: FdtNode<'_, '_>,
        compatible: &str,
    ) -> Result<Option<Self>> {
        // These compatibles select word access without consulting the properties.
        let width = if matches!(compatible, "snps,dw-apb-uart" | "allwinner,sunxi-uart") {
            RegisterWidth::Word32
        } else {
            match (
                u32_property(node, "reg-shift"),
                u32_property(node, "reg-io-width"),
            ) {
                (None | Some(0), None | Some(1)) => RegisterWidth::Byte,
                (Some(2), Some(4)) => RegisterWidth::Word32,
                _ => return Ok(None),
            }
        };
        let span = match width {
            RegisterWidth::Byte => U8_SPAN,
            RegisterWidth::Word32 => U32_SPAN,
        };
        let registers = fdt.reg(node)?.subrange(0, span)?;
        if matches!(width, RegisterWidth::Word32)
            && !registers.has_aligned_bounds(align_of::<u32>())
        {
            return Err(Error::InvalidParam);
        }
        Ok(Some(Self {
            registers: MmioRegion::acquire(registers)?,
            width,
        }))
    }

    fn read_reg(&self, register: Register) -> Result<u8> {
        match self.width {
            RegisterWidth::Byte => self.registers.read(register.index()),
            RegisterWidth::Word32 => self
                .registers
                .read::<u32>(register.index() * size_of::<u32>())
                .map(|value| value as u8),
        }
    }

    fn write_reg(&self, register: Register, value: u8) -> Result<()> {
        match self.width {
            RegisterWidth::Byte => self.registers.write(register.index(), value),
            RegisterWidth::Word32 => self
                .registers
                .write(register.index() * size_of::<u32>(), u32::from(value)),
        }
    }

    fn line_status(&self) -> Result<LineStatus> {
        Ok(LineStatus::from_bits_retain(
            self.read_reg(Register::LineStatus)?,
        ))
    }
}

impl ConsoleDevice for Uart16550 {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let mut count = 0;
        for byte in buf.iter_mut() {
            if !self.line_status()?.contains(LineStatus::DATA_READY) {
                break;
            }
            *byte = self.read_reg(Register::Data)?;
            count += 1;
        }
        Ok(count)
    }

    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        let mut count = 0;
        for &byte in buf {
            if !self
                .line_status()?
                .contains(LineStatus::TX_HOLDING_REGISTER_EMPTY)
            {
                break;
            }
            self.write_reg(Register::Data, byte)?;
            count += 1;
        }
        Ok(count)
    }
}
