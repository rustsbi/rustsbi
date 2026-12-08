//! Firmware IPI ownership, interrupt modes, and delivery.

mod delivery;
mod event;
pub mod imsic;

use alloc::boxed::Box;
use core::sync::atomic::AtomicUsize;
use csr::{Set, Write, standard::isa::privileged::machine::Mip};
use imsic::Imsic;

use crate::{
    Error, Result,
    hart::{HartId, PerHart},
    irq,
    sync::Once,
};

pub use event::IpiEvent;
pub use riscv_csr_spec::standard::aia::Iid;

static IPI: Once<Ipi> = Once::new();

/// Firmware IPI delivery through the platform's selected interrupt mode.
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
    pub fn software(device: Box<dyn IpiDevice<Software>>) -> Result<Self> {
        Ok(Self::new(Device::Software(device)))
    }

    /// Constructs an IPI service using a machine external interrupt device.
    pub fn external(device: Box<dyn IpiDevice<External>>) -> Result<Self> {
        let imsic = imsic::get().ok_or(Error::InvalidState)?;
        Ok(Self::new(Device::External { device, imsic }))
    }
}

pub(crate) fn uses_imsic() -> bool {
    matches!(
        IPI.get().map(|ipi| &ipi.device),
        Some(Device::External { .. })
    )
}

/// Registers the platform's single firmware IPI object.
pub fn init(ipi: Ipi) -> Result<()> {
    let mut initialized = false;
    IPI.call_once(|| {
        initialized = true;
        ipi
    });
    initialized.then_some(()).ok_or(Error::AlreadyInitialized)
}

/// Returns the registered firmware IPI object, if initialized.
pub fn get() -> Option<&'static Ipi> {
    IPI.get()
}

/// Sets the supervisor software interrupt pending bit (`mip.SSIP`) on the current hart.
pub fn set_supervisor_pending() {
    let _irq = irq::disable_local();
    // SAFETY: Local interrupts are masked and Runtime owns this hart's SSIP bit.
    unsafe { Mip::write(Set(Mip::SSIP)) };
}

/// Acknowledgement context associated with an IPI interrupt mode.
pub trait InterruptMode: Sized + 'static {
    /// Hardware context needed to acknowledge an incoming IPI.
    type Context;
}

/// Firmware IPIs delivered as machine software interrupts.
pub enum Software {}

/// Firmware IPIs delivered as machine external interrupts through an IMSIC.
pub enum External {}

impl InterruptMode for Software {
    type Context = ();
}

impl InterruptMode for External {
    type Context = Imsic;
}

/// Acknowledgement of the current hart's firmware IPI source.
pub trait Acknowledge<M: InterruptMode> {
    /// Acknowledges this hart's source before pending events are observed.
    fn acknowledge(&self, context: &M::Context) -> Result<bool>;
}

/// A platform controller that sends firmware IPIs through interrupt mode `M`.
pub trait IpiDevice<M: InterruptMode>: Acknowledge<M> + Send + Sync {
    /// Sends a hardware IPI to `hart`.
    fn send_ipi(&self, hart: HartId) -> Result<()>;
}

impl<T: IpiDevice<External> + ?Sized> Acknowledge<External> for T {
    fn acknowledge(&self, imsic: &Imsic) -> Result<bool> {
        let irq = irq::disable_local();
        Ok(imsic.claim(&irq))
    }
}
