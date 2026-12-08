//! Syscon reset actions and MMIO command execution.

use runtime::{
    Error, Result,
    memory::{MmioRegion, io_barrier},
};

use super::super::{ResetDevice, ResetReason, ResetRequest, ResetType};
use super::description::{ActionDesc, Desc};

/// A syscon reset device with optional poweroff and reboot actions.
pub(in crate::driver::reset) struct SysconReset {
    poweroff: Option<SysconAction>,
    reboot: Option<SysconAction>,
}

impl SysconReset {
    pub(in crate::driver::reset) fn init(description: Desc) -> Result<Self> {
        let poweroff_range = description.poweroff.as_ref().map(|desc| desc.registers);
        let poweroff = description
            .poweroff
            .map(|desc| SysconAction::init(desc, None))
            .transpose()?;
        let reboot = description
            .reboot
            .map(|desc| {
                let shared = poweroff_range
                    .filter(|&range| range == desc.registers)
                    .and(poweroff.as_ref());
                SysconAction::init(desc, shared)
            })
            .transpose()?;
        Ok(Self { poweroff, reboot })
    }
}

impl ResetDevice for SysconReset {
    fn system_reset(&mut self, request: ResetRequest) -> Result<!> {
        match (request.reset_type, request.reset_reason) {
            (ResetType::Shutdown, ResetReason::NoReason | ResetReason::SystemFailure) => self
                .poweroff
                .as_ref()
                .map_or(Err(Error::InvalidArgs), SysconAction::execute),
            (
                ResetType::ColdReboot | ResetType::WarmReboot,
                ResetReason::NoReason | ResetReason::SystemFailure,
            ) => self
                .reboot
                .as_ref()
                .map_or(Err(Error::InvalidArgs), SysconAction::execute),
            _ => Err(Error::InvalidArgs),
        }
    }
}

/// One acquired syscon word and its masked update.
struct SysconAction {
    registers: MmioRegion,
    value: u32,
    mask: u32,
}

impl SysconAction {
    fn init(description: ActionDesc, shared: Option<&Self>) -> Result<Self> {
        let ActionDesc {
            registers: range,
            value,
            mask,
            ..
        } = description;
        // Poweroff and reboot can target the same word.
        // Reuse its mapping because the allocator rejects overlapping acquisitions.
        let registers = match shared {
            Some(action) => action.registers.clone(),
            None => MmioRegion::acquire(range)?,
        };
        Ok(Self {
            registers,
            value,
            mask,
        })
    }

    fn execute(&self) -> Result<!> {
        // Order earlier memory and device accesses before issuing reset.
        io_barrier();
        let Ok(old) = self.registers.read::<u32>(0) else {
            return Err(Error::IoError);
        };
        let value = (u32::from_le(old) & !self.mask) | (self.value & self.mask);
        if self.registers.write(0, value.to_le()).is_err() {
            return Err(Error::IoError);
        }
        io_barrier();
        // A successful reset never returns; reaching this point is an I/O
        // failure.
        Err(Error::IoError)
    }
}
