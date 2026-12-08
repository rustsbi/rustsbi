//! Selection of this hart's time CSR or the platform timer device.

use csr::{Read, standard::isa::unprivileged::Time};

use super::TimerDevice;
use crate::{Result, irq::DisabledLocalIrqGuard};

#[derive(Clone, Copy)]
pub(super) enum Tick {
    Csr,
    Device,
}

impl Tick {
    pub(super) fn detect(_irq: &DisabledLocalIrqGuard) -> Self {
        // SAFETY: `.ex_table` handles absent `time` CSR with local IRQs disabled.
        let present = unsafe { Time::try_read() }.is_ok();
        if present { Self::Csr } else { Self::Device }
    }

    pub(super) fn read(&self, device: Option<&dyn TimerDevice>) -> Result<Option<u64>> {
        match self {
            Self::Csr => Ok(Some(Time::read())),
            Self::Device => match device {
                Some(device) => device.read_time(),
                None => Ok(None),
            },
        }
    }
}
