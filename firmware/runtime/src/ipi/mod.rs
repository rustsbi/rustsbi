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
    hart::{HartId, PerHart, fence},
    irq,
    sync::Once,
};

pub use event::IpiEvent;
pub use riscv_csr_spec::standard::aia::Iid;

static IPI: Once<Ipi> = Once::new();

/// Firmware IPI delivery through the platform's selected interrupt mode.
pub(crate) struct Ipi {
    device: Device,
    pending: PerHart<AtomicUsize>,
    handlers: [Once<fn(HartId)>; event::EXTERNAL_EVENT_COUNT],
}

enum Device {
    Software(Box<dyn IpiDevice<Software>>),
    External {
        device: Box<dyn IpiDevice<External>>,
        imsic: &'static Imsic,
    },
}

/// Registers the platform's firmware IPI service using a machine software interrupt device.
pub fn init_software(device: Box<dyn IpiDevice<Software>>) -> Result<()> {
    IPI.try_init_with(|| {
        fence::init_remote()?;
        Ok(Ipi::new(Device::Software(device)))
    })
    .map(|_| ())
}

/// Registers the platform's firmware IPI service using a machine external interrupt device.
pub fn init_external(device: Box<dyn IpiDevice<External>>) -> Result<()> {
    let imsic = imsic::get().ok_or(Error::InvalidState)?;
    IPI.try_init_with(|| {
        fence::init_remote()?;
        Ok(Ipi::new(Device::External { device, imsic }))
    })
    .map(|_| ())
}

/// Reports whether the firmware IPI service has been initialized.
pub fn is_available() -> bool {
    IPI.get().is_some()
}

/// Reports whether the initialized firmware IPI service uses machine IMSIC delivery.
pub fn uses_imsic() -> bool {
    matches!(
        IPI.get().map(|ipi| &ipi.device),
        Some(Device::External { .. })
    )
}

/// Registers a permanent handler for a firmware IPI event.
///
/// Runtime invokes the handler on the target hart in M-mode with local
/// machine interrupts disabled.
pub fn register(event: IpiEvent, handler: fn(HartId)) -> Result<()> {
    IPI.get()
        .ok_or(Error::InvalidState)?
        .register_handler(event, handler)
}

/// Sends a firmware event to the target harts.
///
/// Supervisor IPIs may be posted in batches. The iterator must be able to
/// yield the next target without waiting for an earlier target to be notified.
pub fn send(event: IpiEvent, targets: impl IntoIterator<Item = HartId>) -> Result<()> {
    IPI.get()
        .ok_or(Error::InvalidState)?
        .send_event(event, targets)
}

pub(crate) fn send_rfence(target: HartId) -> Result<()> {
    IPI.get().ok_or(Error::InvalidState)?.send_rfence(target)
}

/// Wakes `target` with a hardware IPI if it is not the current hart.
pub fn wake_hart(target: HartId) -> Result<()> {
    IPI.get().ok_or(Error::InvalidState)?.wake_target(target)
}

pub(crate) fn get() -> Option<&'static Ipi> {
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
    ///
    /// After initialization, the device must reliably notify every enabled hart
    /// because multiple events may share a single interrupt.
    fn send_ipi(&self, hart: HartId) -> Result<()>;
}

impl<T: IpiDevice<External> + ?Sized> Acknowledge<External> for T {
    fn acknowledge(&self, imsic: &Imsic) -> Result<bool> {
        let irq = irq::disable_local();
        Ok(imsic.claim(&irq))
    }
}
