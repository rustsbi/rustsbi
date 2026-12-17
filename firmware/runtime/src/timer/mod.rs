//! Supervisor timer comparison registers, platform machine timers, and time reads.

mod sstc;
mod tick;

use alloc::boxed::Box;
use core::mem::ManuallyDrop;
use csr::{
    Clear, Read, Set, Write,
    standard::isa::privileged::machine::{Mie, Mip},
};

use crate::{
    Error, Result,
    hart::{HartId, hart_local},
    irq::{self, DisabledLocalIrqGuard},
    sync::Once,
};
use sstc::Sstc;
use tick::Tick;

hart_local! {
    static TICK: ManuallyDrop<Once<Tick>> = ManuallyDrop::new(Once::new());
}

/// The platform timer and current-hart supervisor timer delivery.
struct Timer {
    device: Option<Box<dyn TimerDevice>>,
}

impl Timer {
    fn set_machine_deadline(&self, deadline: u64) -> Result<()> {
        let device = self.device.as_ref().ok_or(Error::NotSupported)?;
        let current_hart = HartId::current();
        let irq = irq::disable_local();
        set_supervisor_pending(&irq, false);
        if let Err(error) = device.set_compare(current_hart, deadline) {
            set_machine_timer_enabled(&irq, false);
            return Err(error);
        }
        set_machine_timer_enabled(&irq, deadline != u64::MAX);
        Ok(())
    }
}

static TIMER: Once<Timer> = Once::new();

/// Registers the platform timer and detects the boot hart's time source.
pub fn init(device: Option<Box<dyn TimerDevice>>) -> Result<()> {
    TIMER
        .try_init_with(|| {
            let irq = irq::disable_local();
            TICK.current().call_once(|| Tick::detect(&irq));
            Ok(Timer { device })
        })
        .map(|_| ())
}

/// Initializes supervisor timer support for the current hart.
pub(crate) fn init_hart(irq: &DisabledLocalIrqGuard) -> Result<()> {
    let timer = TIMER.get().ok_or(Error::InvalidState)?;
    let hart = HartId::current();
    if let Some(device) = &timer.device
        && !Mie::read().get(Mie::MTIE)
        && Mip::read().get(Mip::MTIP)
    {
        let _ = device.set_compare(hart, u64::MAX);
    }
    TICK.current().call_once(|| Tick::detect(irq));
    Sstc::init_hart(irq);
    Ok(())
}

/// Reports whether a supervisor timer backend (Sstc or platform device) is available on this hart.
#[inline]
pub fn is_available() -> bool {
    Sstc::current().is_some() || TIMER.get().is_some_and(|timer| timer.device.is_some())
}

/// Sets the current hart's supervisor deadline (`u64::MAX` cancels it).
#[inline]
pub fn set_deadline(deadline: u64) -> Result<()> {
    if let Some(sstc) = Sstc::current() {
        sstc.set_deadline(deadline);
        Ok(())
    } else {
        TIMER
            .get()
            .ok_or(Error::InvalidState)?
            .set_machine_deadline(deadline)
    }
}

/// Reads this hart's `time` CSR or the platform timer's counter, if available.
pub fn now() -> Result<Option<u64>> {
    let timer = TIMER.get().ok_or(Error::InvalidState)?;
    let tick = match TICK.current().get().copied() {
        Some(tick) => tick,
        None => {
            let irq = irq::disable_local();
            *TICK.current().call_once(|| Tick::detect(&irq))
        }
    };
    tick.read(timer.device.as_deref())
}

/// A platform machine timer block.
pub trait TimerDevice: Send + Sync {
    /// Programs one hart's comparator (`u64::MAX` cancels the deadline).
    fn set_compare(&self, hart: HartId, deadline: u64) -> Result<()>;

    /// Reads this block's counter when it exposes one.
    fn read_time(&self) -> Result<Option<u64>> {
        Ok(None)
    }
}

/// Masks the machine timer source and reports the interrupt to the supervisor.
pub(crate) fn on_interrupt(irq: &DisabledLocalIrqGuard) {
    set_machine_timer_enabled(irq, false);
    set_supervisor_pending(irq, true);
}

fn set_machine_timer_enabled(_irq: &DisabledLocalIrqGuard, enabled: bool) {
    // SAFETY: Local interrupts are disabled and only MTIE is edited.
    unsafe {
        if enabled {
            Mie::write(Set(Mie::MTIE));
        } else {
            Mie::write(Clear(Mie::MTIE));
        }
    }
}

fn set_supervisor_pending(_irq: &DisabledLocalIrqGuard, pending: bool) {
    // SAFETY: Local interrupts are disabled and only STIP is updated.
    unsafe {
        if pending {
            Mip::write(Set(Mip::STIP));
        } else {
            Mip::write(Clear(Mip::STIP));
        }
    }
}
