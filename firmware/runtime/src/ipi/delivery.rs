//! Firmware IPI interrupt protocol.

use csr::{
    Clear, Set, Write,
    standard::isa::{privileged::machine::Mie, values::trap::Interrupt},
};

use super::{Device, Ipi, IpiEvent, event::InternalEvent};
use crate::{Error, Result, hart::HartId, instruction::fence_wo, irq::DisabledLocalIrqGuard};

impl Ipi {
    pub(super) fn send_event(
        &self,
        event: IpiEvent,
        targets: impl IntoIterator<Item = HartId>,
    ) -> Result<()> {
        if self.handler(event).is_none() {
            return Err(Error::InvalidState);
        }
        let internal = InternalEvent::from(event);
        let targets = targets.into_iter();
        // Small target sets cost less to notify directly than to stage in a batch.
        if targets.size_hint().1.is_none_or(|n| n > 4) {
            return self.send_batch(internal, targets, |_| {});
        }
        for hart in targets {
            // The receiver acknowledges the interrupt before draining the bitmap.
            if self.post(hart, internal) {
                self.send_hardware_ipi(hart)?;
            }
        }
        Ok(())
    }

    /// Consume every target, even on failure, so the sender can retire all
    /// outstanding bits by cancellation or remote completion.
    pub(crate) fn send_rfence(
        &self,
        targets: impl Iterator<Item = HartId>,
        on_error: impl FnMut(HartId),
    ) -> Result<()> {
        self.send_batch(InternalEvent::Rfence, targets, on_error)
    }

    #[inline]
    fn send_batch(
        &self,
        event: InternalEvent,
        mut targets: impl Iterator<Item = HartId>,
        mut on_error: impl FnMut(HartId),
    ) -> Result<()> {
        let mut result = Ok(());
        // Bound stack use independently of the number of harts in the system.
        const BATCH: usize = 16;
        let mut notify = [HartId::current(); BATCH];
        loop {
            let mut count = 0;
            let mut done = false;
            for _ in 0..BATCH {
                let Some(target) = targets.next() else {
                    done = true;
                    break;
                };
                if self.post(target, event) {
                    notify[count] = target;
                    count += 1;
                }
            }
            if count != 0 {
                // Order every bitmap update in this batch before any MMIO notification.
                fence_wo();
                for &target in &notify[..count] {
                    // Attempt all published notifications even if one device write fails.
                    if let Err(error) = self.notify(target) {
                        on_error(target);
                        result = result.and(Err(error));
                    }
                }
            }
            if done {
                return result;
            }
            if event == InternalEvent::Supervisor {
                result?;
            }
        }
    }

    pub(super) fn wake_target(&self, target: HartId) -> Result<()> {
        if target != HartId::current() {
            self.send_hardware_ipi(target).map_err(|_| Error::Io)?;
        }
        Ok(())
    }

    pub(crate) fn send_hardware_ipi(&self, hart: HartId) -> Result<()> {
        fence_wo();
        self.notify(hart)
    }

    /// Notifies a hart after the caller has ordered pending writes with `fence w,o`.
    fn notify(&self, hart: HartId) -> Result<()> {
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
