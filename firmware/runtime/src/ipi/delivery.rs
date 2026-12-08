//! Firmware IPI interrupt protocol.

use csr::{
    Clear, Set, Write,
    standard::isa::{privileged::machine::Mie, values::trap::Interrupt},
};

use super::{Device, Ipi, IpiEvent};
use crate::{Error, Result, hart::HartId, instruction::fence_wo, irq::DisabledLocalIrqGuard};

impl Ipi {
    /// Sends a firmware event to the target harts.
    pub fn send(&self, event: IpiEvent, targets: impl IntoIterator<Item = HartId>) -> Result<()> {
        if self.handler(event).is_none() {
            return Err(Error::InvalidState);
        }
        for hart in targets {
            self.post(hart, event);
            self.send_hardware_ipi(hart)?;
        }
        Ok(())
    }

    /// Wakes `target` with a hardware IPI if it is not the current hart.
    pub fn wake_hart(&self, target: HartId) -> Result<()> {
        if target != HartId::current().expect("BUG: current hart not in topology") {
            self.send_hardware_ipi(target).map_err(|_| Error::IoError)?;
        }
        Ok(())
    }

    pub(crate) fn send_hardware_ipi(&self, hart: HartId) -> Result<()> {
        fence_wo();
        match &self.device {
            Device::Software(device) => device.send_ipi(hart),
            Device::External { device, .. } => device.send_ipi(hart),
        }
    }

    pub(crate) fn acknowledge(&self, _irq: &DisabledLocalIrqGuard) -> Result<bool> {
        match &self.device {
            Device::Software(device) => device.acknowledge(&()),
            Device::External { device, imsic } => device.acknowledge(imsic),
        }
    }

    /// Acknowledges `source` only when it belongs to the selected device.
    pub(crate) fn acknowledge_source(
        &self,
        source: Interrupt,
        irq: &DisabledLocalIrqGuard,
    ) -> Result<bool> {
        match (&self.device, source) {
            (Device::Software(_), Interrupt::MachineSoftware)
            | (Device::External { .. }, Interrupt::MachineExternal) => self.acknowledge(irq),
            _ => Ok(false),
        }
    }

    /// Initializes this hart's IPI state after Runtime installs its trap entry.
    pub(crate) fn init_hart(&self, irq: &DisabledLocalIrqGuard) -> Result<()> {
        if let Device::External { imsic, .. } = &self.device {
            imsic.init_hart(irq)?;
        }
        self.acknowledge(irq).map(|_| ())
    }

    pub(crate) fn enable_interrupt(&self, _irq: &DisabledLocalIrqGuard) {
        // SAFETY: Boot installed the trap entry and local interrupts stay
        // disabled until both enable bits match the selected wake source.
        unsafe {
            match self.device {
                Device::Software(_) => {
                    Mie::write(Set(Mie::MSIE));
                    Mie::write(Clear(Mie::MEIE));
                }
                Device::External { .. } => {
                    Mie::write(Clear(Mie::MSIE));
                    Mie::write(Set(Mie::MEIE));
                }
            }
        }
    }
}
