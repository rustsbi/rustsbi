//! Sunxi V104 watchdog MMIO device.

use core::{
    mem::{align_of, size_of},
    time::Duration,
};
use runtime::{
    Error, Result,
    memory::{MmioRegion, io_barrier},
};

use super::super::super::{
    ResetDevice, ResetReason, ResetRequest, ResetType, Timebase, halt_after_reset,
};
use super::description::Desc;

#[repr(usize)]
#[derive(Clone, Copy)]
enum Register {
    Config = 0x14,
    Mode = 0x18,
}

const REGISTER_SPAN: usize = Register::Mode as usize + size_of::<u32>();
const UPDATE_KEY: u32 = 0x16aa << 16;
const CONFIG_ENABLE: u32 = 1 << 0;
const MODE_ENABLE: u32 = 1 << 0;
const RESET_DISABLE_DELAY: Duration = Duration::from_millis(1);

/// A V104 watchdog bound to its MMIO window and platform timebase.
pub(in crate::driver::reset) struct V104Watchdog {
    registers: MmioRegion,
    timebase: Timebase,
}

impl V104Watchdog {
    pub(in crate::driver::reset) fn init(description: Desc) -> Result<Self> {
        let Desc {
            registers,
            timebase_frequency_hz,
        } = description;
        let timebase = timebase_frequency_hz
            .and_then(Timebase::new)
            .ok_or(Error::InvalidArgs)?;
        let registers = registers.subrange(0, REGISTER_SPAN)?;
        if !registers.start().is_aligned_to(align_of::<u32>()) {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            registers: MmioRegion::acquire(registers)?,
            timebase,
        })
    }

    fn read(&self, register: Register) -> Result<u32> {
        self.registers
            .read::<u32>(register as usize)
            .map(u32::from_le)
    }

    fn write(&mut self, register: Register, value: u32) -> Result<()> {
        self.registers.write(register as usize, value.to_le())?;
        // Order each device write before the next register access or delay.
        io_barrier();
        Ok(())
    }

    fn start_reset(&mut self) -> Result<()> {
        io_barrier();
        // Stop an active watchdog before programming its reset mode.
        self.write(Register::Mode, UPDATE_KEY)?;
        // Clear the reset selection before the required delay,
        // preserving the other `CFG` fields.
        let config = self.read(Register::Config)?;
        self.write(Register::Config, (config & !CONFIG_ENABLE) | UPDATE_KEY)?;
        self.timebase.delay(RESET_DISABLE_DELAY)?;

        // Select system reset and the shortest hardware timeout (encoding 0).
        self.write(Register::Config, UPDATE_KEY | CONFIG_ENABLE)?;
        let mode = self.read(Register::Mode)?;
        self.write(Register::Mode, mode | MODE_ENABLE | UPDATE_KEY)
    }
}

impl ResetDevice for V104Watchdog {
    fn system_reset(&mut self, request: ResetRequest) -> Result<!> {
        // The watchdog can trigger a reset but cannot power off the system,
        // and it has no field for an SBI- or vendor-specific reason.
        if !matches!(
            (request.reset_type, request.reset_reason),
            (
                ResetType::ColdReboot | ResetType::WarmReboot,
                ResetReason::NoReason | ResetReason::SystemFailure,
            )
        ) {
            return Err(Error::InvalidArgs);
        }
        self.start_reset().map_err(|_| Error::IoError)?;
        // Reset is asynchronous. Park while the watchdog counts down.
        halt_after_reset()
    }
}
