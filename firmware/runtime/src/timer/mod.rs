//! Supervisor timer comparison registers, platform machine timers, and time reads.

mod routing;
mod sstc;
mod tick;

pub use routing::{TimerGroupPlan, plan_timer_group};

use alloc::boxed::Box;
use csr::{
    Clear, Read, Set, Write,
    standard::isa::privileged::machine::{Mie, Mip},
};

use crate::{
    Error, Result,
    hart::{HartId, PerHart},
    irq::{self, DisabledLocalIrqGuard},
    sync::Once,
};
use sstc::Sstc;
use tick::Tick;

#[derive(Default)]
struct HartTimer {
    tick: Once<Tick>,
    sstc: Once<Option<Sstc>>,
}

/// The platform timer and current-hart supervisor timer delivery.
pub struct Timer {
    device: Option<Box<dyn TimerDevice>>,
    harts: PerHart<HartTimer>,
}

impl Timer {
    fn sstc(&self, hart: HartId) -> Option<Sstc> {
        self.harts.get(hart).sstc.get().copied().flatten()
    }

    /// Sets the current hart's supervisor deadline (`u64::MAX` cancels it).
    pub fn set_deadline(&self, deadline: u64) -> Result<()> {
        let current_hart = HartId::current().expect("BUG: current hart not in topology");
        match (self.sstc(current_hart), &self.device) {
            (Some(sstc), _) => {
                sstc.set_deadline(deadline);
                Ok(())
            }
            (None, Some(device)) => {
                let irq = irq::disable_local();
                set_supervisor_pending(&irq, false);
                if let Err(error) = device.set_compare(current_hart, deadline) {
                    set_machine_timer_enabled(&irq, false);
                    return Err(error);
                }
                set_machine_timer_enabled(&irq, deadline != u64::MAX);
                Ok(())
            }
            (None, None) => Err(Error::NotSupported),
        }
    }
}

static TIMER: Once<Timer> = Once::new();

/// Registers the platform timer and detects the boot hart's time source.
pub fn init(device: Option<Box<dyn TimerDevice>>) -> Result<()> {
    let mut initialized = false;
    TIMER.call_once(|| {
        let timer = Timer {
            device,
            harts: PerHart::new(|_| HartTimer::default())
                .expect("BUG: topology must be published before timer::init"),
        };
        let irq = irq::disable_local();
        timer
            .harts
            .get(HartId::current().expect("BUG: current hart not in topology"))
            .tick
            .call_once(|| Tick::detect(&irq));
        initialized = true;
        timer
    });
    initialized.then_some(()).ok_or(Error::AlreadyInitialized)
}

/// Initializes supervisor timer support for the current hart.
/// Initializes timer hardware on the current hart.
pub fn init_hart(irq: &DisabledLocalIrqGuard) -> Result<()> {
    let timer = TIMER.get().ok_or(Error::InvalidState)?;
    let hart = HartId::current().expect("BUG: current hart not in topology");
    let state = timer.harts.get(hart);
    if let Some(device) = &timer.device
        && !Mie::read().get(Mie::MTIE)
        && Mip::read().get(Mip::MTIP)
    {
        let _ = device.set_compare(hart, u64::MAX);
    }
    state.tick.call_once(|| Tick::detect(irq));
    if let Some(sstc) = *state.sstc.call_once(|| Sstc::detect(irq)) {
        sstc.enable_supervisor_access(irq);
    }
    Ok(())
}

/// Returns the initialized timer available to the current hart, if present.
pub fn get() -> Option<&'static Timer> {
    let timer = TIMER.get()?;
    (timer.device.is_some() || timer.sstc(HartId::current().expect("BUG: current hart not in topology")).is_some()).then_some(timer)
}

/// Reads this hart's `time` CSR or the platform timer's counter, if available.
pub fn now() -> Result<Option<u64>> {
    let timer = TIMER.get().ok_or(Error::InvalidState)?;
    let state = timer.harts.get(HartId::current().expect("BUG: current hart not in topology"));
    let tick = match state.tick.get().copied() {
        Some(tick) => tick,
        None => {
            let irq = irq::disable_local();
            *state.tick.call_once(|| Tick::detect(&irq))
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
