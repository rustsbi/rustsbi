//! Firmware IPI ownership and interrupt delivery.

mod delivery;
mod event;
pub mod imsic;
mod mode;

use crate::{
    Error as RuntimeError,
    hart::{HartId, PerHart},
    rustsbi::spec::binary::Error as SbiError,
};
use alloc::boxed::Box;
use core::sync::atomic::AtomicUsize;
pub use event::IpiEvent;
use imsic::Imsic;
pub(crate) use mode::InterruptMode;
pub use riscv_csr_spec::standard::aia::Iid;
use spin::Once;

static IPI: Once<Ipi> = Once::new();

/// Firmware IPI delivery through the platform's selected interrupt mode.
///
/// The device and local interrupt operations stay in Runtime.
pub struct Ipi {
    device: Device,
    pending: PerHart<AtomicUsize>,
    handlers: [Once<fn(HartId)>; event::EVENT_COUNT],
}

enum Device {
    Software(Box<dyn IpiDevice<Software>>),
    External {
        device: Box<dyn IpiDevice<External>>,
        imsic: &'static Imsic,
    },
}

impl Ipi {
    /// Constructs an IPI service using a machine software interrupt device.
    ///
    /// Returns [`RuntimeError::NotReady`] if the hart topology is not published.
    pub fn software(device: Box<dyn IpiDevice<Software>>) -> crate::Result<Self> {
        Self::new(Device::Software(device))
    }

    /// Constructs an IPI service using a machine external interrupt device.
    ///
    /// Returns [`RuntimeError::NotReady`] if the hart topology or Runtime's IMSIC is
    /// not published.
    pub fn external(device: Box<dyn IpiDevice<External>>) -> crate::Result<Self> {
        let imsic = imsic::get().ok_or(RuntimeError::NotReady)?;
        Self::new(Device::External { device, imsic })
    }
}

pub(crate) fn uses_imsic() -> bool {
    matches!(
        IPI.get().map(|ipi| &ipi.device),
        Some(Device::External { .. })
    )
}

/// Registers the platform's single firmware IPI object.
///
/// A second registration returns [`RuntimeError::AlreadyInitialized`].
pub fn init(ipi: Ipi) -> crate::Result<()> {
    let mut initialized = false;
    IPI.call_once(|| {
        initialized = true;
        ipi
    });
    if initialized {
        Ok(())
    } else {
        Err(RuntimeError::AlreadyInitialized)
    }
}

/// Returns the registered firmware IPI object.
///
/// Returns `None` before registration.
pub fn get() -> Option<&'static Ipi> {
    IPI.get()
}

/// Firmware IPIs delivered as machine software interrupts.
pub enum Software {}

/// Firmware IPIs delivered as machine external interrupts through an IMSIC.
pub enum External {}

/// An error encountered when sending or acknowledging a firmware IPI.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// The event has no registered handler, or the controller could not signal
    /// or acknowledge the interrupt.
    Failed,
}

impl From<Error> for SbiError {
    fn from(error: Error) -> Self {
        match error {
            Error::Failed => Self::Failed,
        }
    }
}

impl From<Error> for RuntimeError {
    fn from(error: Error) -> Self {
        match error {
            Error::Failed => Self::IoError,
        }
    }
}

/// Result of sending or acknowledging a firmware IPI.
pub type Result<T> = core::result::Result<T, Error>;

/// Acknowledgement of the current hart's firmware IPI source.
///
/// [`Software`] devices use an empty `()` context.
/// [`External`] devices use Runtime's fixed implementation, which requires
/// its privately held machine IMSIC.
pub trait Acknowledge<M: InterruptMode> {
    /// Acknowledges this hart's source before pending events are observed.
    ///
    /// Software devices return `true` after clearing their dedicated source.
    /// External devices return whether the claimed identity is the firmware IPI.
    /// Returns [`Error::Failed`] if acknowledgement fails.
    ///
    /// Runtime invokes this in M-mode after initializing this hart's IPI state,
    /// with local machine interrupts disabled.
    fn acknowledge(&self, context: &M::Context) -> Result<bool>;
}

/// A platform controller that sends firmware IPIs through interrupt mode `M`.
///
/// Calls may run concurrently on different harts.
/// A failed signal does not guarantee delivery; callers decide whether to
/// report or retry.
/// Software devices must also implement [`Acknowledge<Software>`].
pub trait IpiDevice<M: InterruptMode>: Acknowledge<M> + Send + Sync {
    /// Sends a hardware IPI to the validated target `hart`.
    fn send_ipi(&self, hart: HartId) -> Result<()>;
}

impl<T: IpiDevice<External> + ?Sized> Acknowledge<External> for T {
    fn acknowledge(&self, imsic: &Imsic) -> Result<bool> {
        crate::irq::with_local_disabled(|irq| Ok(imsic.claim(irq)))
    }
}
