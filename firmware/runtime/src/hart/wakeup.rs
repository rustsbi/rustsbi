//! Platform hardware-reset wakeup controller registration and hart release.

use alloc::boxed::Box;

use super::HartId;
use crate::{Error, Result, instruction::fence_wo, ipi, sync::Once};

/// A platform hardware-reset hart-release controller.
pub trait ResetWakeupDevice: Send + Sync {
    /// Releases `hart` from hardware reset so it enters Runtime's reset entry.
    ///
    /// Returns `Ok(true)` when hardware reset release was signaled, or `Ok(false)`
    /// when `hart` has already entered Runtime and should be woken via IPI instead.
    fn wake_from_reset(&self, hart: HartId) -> Result<bool>;
}

static WAKEUP: Once<Box<dyn ResetWakeupDevice>> = Once::new();

/// Registers the platform hardware-reset wakeup controller once during coldboot.
pub fn init(device: Box<dyn ResetWakeupDevice>) -> Result<()> {
    let mut initialized = false;
    WAKEUP.call_once(|| {
        initialized = true;
        device
    });
    initialized.then_some(()).ok_or(Error::AlreadyAvailable)
}

pub(super) fn wake_target(hart: HartId) -> Result<()> {
    if let Some(device) = WAKEUP.get().map(Box::as_ref) {
        // Order the caller's `StartPending` store before any outgoing MMIO write.
        fence_wo();
        if device.wake_from_reset(hart)? {
            return Ok(());
        }
    }
    ipi::get()
        .ok_or(Error::InvalidState)?
        .send_hardware_ipi(hart)
}
