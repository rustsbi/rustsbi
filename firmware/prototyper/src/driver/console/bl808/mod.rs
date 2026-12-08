//! Bouffalo Lab BL808 UART.
//!
//! # References
//!
//! - Hardware manual: [BL808 Reference Manual v1.3](https://github.com/bouffalolab/bl_docs/blob/665e7daa84b498a767e656f458f26aca3be4fd45/BL808_RM/en/BL808_RM_en_1.3.pdf),
//!   UART chapter — register layout and FIFO count fields.

mod description;
mod device;

use core::mem::align_of;
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
};

use self::device::SPAN;
pub(super) use description::Desc;
pub(super) use device::Device;

/// Parses a BL808 UART node and validates its register window.
pub(super) fn describe(fdt: &DeviceTreeView<'_>, node: FdtNode<'_, '_>) -> Result<Desc> {
    let registers = fdt.reg(node)?.subrange(0, SPAN)?;
    if !registers.has_aligned_bounds(align_of::<u32>()) {
        return Err(Error::InvalidParam);
    }
    Ok(Desc { registers })
}
