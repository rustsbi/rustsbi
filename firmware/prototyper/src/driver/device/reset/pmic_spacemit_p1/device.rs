//! SpacemiT P1 PMIC power-control device.

use bitflags::bitflags;
use runtime::{
    memory::MemoryRegistry,
    reset::{Error, Result},
};

use super::super::{ResetDevice, ResetReason, ResetRequest, ResetType};
use super::controller::K1I2cController;
use super::description::{Desc, I2cAddress};

#[repr(u8)]
enum Register {
    PowerControl2 = 0x7e,
}

bitflags! {
    struct PowerControl: u8 {
        const RESET = 1 << 1;
        const SHUTDOWN = 1 << 2;
    }
}

impl PowerControl {
    fn for_request(req: ResetRequest) -> Option<Self> {
        match (req.reset_type(), req.reset_reason()) {
            (ResetType::Shutdown, ResetReason::NoReason | ResetReason::SystemFailure) => {
                Some(Self::SHUTDOWN)
            }
            (
                ResetType::ColdReboot | ResetType::WarmReboot,
                ResetReason::NoReason | ResetReason::SystemFailure,
            ) => Some(Self::RESET),
            _ => None,
        }
    }
}

/// A P1 PMIC bound to the K1 I2C controller that reaches it.
pub(in crate::driver::device::reset) struct P1Pmic {
    i2c: K1I2cController,
    address: I2cAddress,
}

impl P1Pmic {
    pub(in crate::driver::device::reset) fn init(
        description: Desc,
        memory: &mut MemoryRegistry,
    ) -> runtime::Result<Self> {
        let Desc {
            controller,
            address,
        } = description;
        Ok(Self {
            i2c: K1I2cController::init(controller, memory)?,
            address,
        })
    }

    fn set_power_control(&self, control: PowerControl) -> runtime::Result<()> {
        // Preserve unrelated power-control bits instead of overwriting them.
        let register = Register::PowerControl2 as u8;
        let current = self.i2c.read_register(self.address, register)?;
        self.i2c.write_register(
            self.address,
            register,
            (PowerControl::from_bits_retain(current) | control).bits(),
        )
    }

    fn park(&self) -> ! {
        loop {
            runtime::instruction::wait_for_interrupt();
        }
    }
}

impl ResetDevice for P1Pmic {
    fn system_reset(&mut self, request: ResetRequest) -> Result<!> {
        let Some(control) = PowerControl::for_request(request) else {
            return Err(Error::InvalidParam);
        };
        if let Err(error) = self.set_power_control(control) {
            error!("P1 PMIC: power-control transaction failed: {error}");
            return Err(Error::Failed);
        }
        self.park()
    }
}
