//! SiFive test finisher: board exit and reset signaling.
//!
//! # References
//!
//! - Platform source: [QEMU SiFive test-finisher implementation](https://github.com/qemu/qemu/blob/99e54ab5e7a6efc945af6d5661842155d1f3fc7a/hw/misc/sifive_test.c) —
//!   finisher register values and exit-code encoding.

use core::mem::{align_of, size_of};
use runtime::{Error, Result, boot::DeviceTreeView, irq, memory::MmioRegion};

use super::{ResetDevice, ResetReason, ResetRequest, ResetType};
use crate::devicetree::{find_unique, is_compatible};

#[repr(usize)]
#[derive(Clone, Copy)]
enum Register {
    Finish = 0x0000,
}

impl Register {
    const fn offset(self) -> usize {
        self as usize
    }
}

const SPAN: usize = Register::Finish.offset() + size_of::<u32>();

/// Discovers and initializes the SiFive test finisher, if present.
pub(super) fn init(fdt: &DeviceTreeView<'_>) -> Result<Option<SifiveTestDevice>> {
    let Some(registers) = find_unique(fdt, |node, _| {
        if !is_compatible(node, &["sifive,test0"]) {
            return Ok(None);
        }
        fdt.reg(node).map(Some)
    })?
    else {
        return Ok(None);
    };
    let registers = registers.subrange(0, SPAN)?;
    if !registers.start().is_aligned_to(align_of::<u32>()) {
        return Err(Error::InvalidParam);
    }
    Ok(Some(SifiveTestDevice {
        registers: MmioRegion::acquire(registers)?,
    }))
}

#[repr(u16)]
enum FinishAction {
    Fail = 0x3333,
    Pass = 0x5555,
    Reset = 0x7777,
}

struct FinishCommand(u32);

impl FinishCommand {
    fn new(action: FinishAction, code: u16) -> Self {
        Self(u32::from(action as u16) | (u32::from(code) << u16::BITS))
    }

    fn for_request(req: ResetRequest) -> Option<Self> {
        match (req.reset_type, req.reset_reason) {
            (ResetType::Shutdown, ResetReason::NoReason) => Some(Self::new(FinishAction::Pass, 0)),
            (ResetType::Shutdown, ResetReason::SystemFailure) => {
                Some(Self::new(FinishAction::Fail, u16::MAX))
            }
            (
                ResetType::ColdReboot | ResetType::WarmReboot,
                ResetReason::NoReason | ResetReason::SystemFailure,
            ) => Some(Self::new(FinishAction::Reset, 0)),
            _ => None,
        }
    }
}

/// SiFive test device used by QEMU to exit or reset.
pub(super) struct SifiveTestDevice {
    registers: MmioRegion,
}

impl SifiveTestDevice {
    fn finish(&mut self, command: FinishCommand) -> Result<!> {
        if self
            .registers
            .write(Register::Finish.offset(), command.0)
            .is_err()
        {
            return Err(Error::Io);
        }
        irq::disable_local_and_halt()
    }
}

impl ResetDevice for SifiveTestDevice {
    fn system_reset(&mut self, request: ResetRequest) -> Result<!> {
        let Some(command) = FinishCommand::for_request(request) else {
            return Err(Error::InvalidParam);
        };
        self.finish(command)
    }
}
