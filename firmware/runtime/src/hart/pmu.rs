//! Hardware performance monitoring unit (PMU), per-hart counters, and Sscofpmf overflow routing.

use csr::{
    Clear, Read, Set, Write,
    standard::isa::{
        privileged::{
            machine::{
                self, HpmCounter, InhibitedCounters, Mcountinhibit, Mcycle, Mideleg, Mie, Minstret,
                Mip, measure_stopped_mhpmcounter,
            },
            supervisor::Scountovf,
        },
        values::trap::{Interrupt, InterruptSet},
    },
};
pub use machine::HardwareCounter as CounterId;

use super::{HartId, hart_local};
use crate::{
    Error, Result,
    irq::{self, DisabledLocalIrqGuard},
    sync::{Once, SpinLock},
};

const PMU_OVERFLOW_BIT: usize = 1 << Interrupt::CounterOverflow.code();

/// Platform-specific hardware PMU overflow-control CSR hooks.
pub(crate) trait OverflowControl: Send + Sync {
    unsafe fn reset_all(&self, irq: &DisabledLocalIrqGuard);
    unsafe fn prepare_start(&self, counter: CounterId, irq: &DisabledLocalIrqGuard);
    unsafe fn disable_interrupt(&self, counter: CounterId, irq: &DisabledLocalIrqGuard);
}

static OVERFLOW_CONTROL: Once<&'static dyn OverflowControl> = Once::new();

/// Publishes platform-specific PMU overflow control once and resets the current
/// hart's overflow CSR state.
///
/// # Safety
///
/// `control` must match the platform's confirmed hardware CSRs on every hart.
pub(crate) unsafe fn install_overflow_control(control: &'static dyn OverflowControl) -> Result<()> {
    OVERFLOW_CONTROL.init(control)?;
    let irq = irq::disable_local();
    // SAFETY: Caller confirmed the platform's overflow CSRs with IRQs disabled.
    unsafe { control.reset_all(&irq) };
    Ok(())
}

/// Serializes `CY` inhibit probes and updates across harts that may share `mcycle`.
static CYCLE_CONTROL: SpinLock<()> = SpinLock::new(());

/// Routing mode for a hart's Sscofpmf local counter overflow interrupt (LCOFI).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverflowRoute {
    /// Delegated to S-mode (`mideleg.LCOFIP = 1`, `mie.LCOFIE = 0`).
    Supervisor,
    /// Routed to M-mode but masked and acknowledged (`mideleg.LCOFIP = 0`, `mie.LCOFIE = 0`).
    MachineMasked,
    /// Routed to M-mode and armed (`mideleg.LCOFIP = 0`, `mie.LCOFIE = 1`).
    MachineArmed,
}

struct HartPmuState {
    widths: [u8; 32],
    counter_index_limit: u8,
    has_sscofpmf: bool,
    can_route_machine_overflow: bool,
}

use core::mem::ManuallyDrop;

hart_local! {
    static PMU_STATE: ManuallyDrop<Once<HartPmuState>> = ManuallyDrop::new(Once::new());
}

/// Probes controllable hardware counters and Sscofpmf overflow routing on the
/// current hart, then stops all programmable counters.
pub(crate) fn init_current(irq: &DisabledLocalIrqGuard) -> Result<()> {
    let widths = detect_widths(irq)?;
    let counter_index_limit = widths
        .iter()
        .rposition(|&width| width != 0)
        .map_or(0, |index| (index + 1) as u8);
    // SAFETY: `.ex_table` handles optional CSR probes with local IRQs disabled.
    let has_sscofpmf = unsafe { Scountovf::try_read() }.is_ok();
    let can_route_machine_overflow = has_sscofpmf && probe_machine_overflow_routing(irq);
    PMU_STATE.current().call_once(|| HartPmuState {
        widths,
        counter_index_limit,
        has_sscofpmf,
        can_route_machine_overflow,
    });
    stop_programmable_locked(irq);
    Ok(())
}

/// Reports whether `hart` supports routing Sscofpmf counter overflow interrupts to M-mode.
#[inline]
pub fn supports_machine_overflow(hart: HartId) -> bool {
    PMU_STATE
        .get(hart)
        .get()
        .is_some_and(|state| state.can_route_machine_overflow)
}

/// Current hart's hardware performance-monitoring unit.
pub struct PerformanceMonitor(&'static HartPmuState);

impl !Send for PerformanceMonitor {}
impl !Sync for PerformanceMonitor {}

impl PerformanceMonitor {
    /// Returns the current hart's performance-monitor handle.
    #[inline]
    pub fn current() -> Self {
        let state = PMU_STATE
            .current()
            .get()
            .expect("BUG: PerformanceMonitor::current called before hart PMU initialization");
        Self(state)
    }

    /// Returns a verified handle for `id` if that counter is controllable on this hart.
    #[inline]
    pub fn counter(&self, id: CounterId) -> Option<Counter> {
        let width = self.0.widths[usize::from(id.index())];
        (width != 0).then_some(Counter {
            id,
            width,
            has_sscofpmf: self.0.has_sscofpmf,
        })
    }

    /// Returns the exclusive upper bound (`max_index + 1`) of controllable hardware counter indices.
    #[inline]
    pub const fn counter_index_limit(&self) -> usize {
        self.0.counter_index_limit as usize
    }

    /// Iterates over all controllable hardware counters detected on this hart.
    pub fn counters(&self) -> impl DoubleEndedIterator<Item = Counter> + '_ {
        (0u16..32).filter_map(|index| {
            let id = CounterId::new(index)?;
            self.counter(id)
        })
    }

    /// Stops all programmable hardware counters (`mhpmcounter3..=31`) and
    /// clears SoC-specific overflow state on the current hart.
    pub fn stop_programmable(&self) {
        let irq = irq::disable_local();
        stop_programmable_locked(&irq);
    }

    /// Updates how the current hart routes its Sscofpmf overflow interrupt.
    pub fn set_overflow_route(&self, route: OverflowRoute, _irq: &DisabledLocalIrqGuard) {
        let delegation = Mideleg::read().bits() & !PMU_OVERFLOW_BIT;
        match route {
            OverflowRoute::Supervisor => {
                // SAFETY: Local IRQs are masked; mask M-mode LCOFI before delegating.
                unsafe {
                    Mie::write(Clear(Mie::LCOFIE));
                    Mideleg::write(InterruptSet::from_bits(delegation | PMU_OVERFLOW_BIT));
                }
            }
            OverflowRoute::MachineMasked => {
                // SAFETY: Local IRQs are masked; clear pending LCOFIP without touching scountovf.
                unsafe {
                    Mie::write(Clear(Mie::LCOFIE));
                    Mip::write(Clear(Mip::LCOFIP));
                    Mideleg::write(InterruptSet::from_bits(delegation));
                }
            }
            OverflowRoute::MachineArmed => {
                // SAFETY: Local IRQs are masked; take M-mode ownership before enabling LCOFIE.
                unsafe {
                    Mideleg::write(InterruptSet::from_bits(delegation));
                    Mie::write(Set(Mie::LCOFIE));
                }
            }
        }
    }

    /// Masks and acknowledges a machine-routed PMU overflow interrupt on the current hart.
    ///
    /// Returns `false` if the overflow interrupt is currently delegated to supervisor mode.
    pub fn acknowledge_overflow(&self, _irq: &DisabledLocalIrqGuard) -> bool {
        if Mideleg::read().bits() & PMU_OVERFLOW_BIT != 0 {
            return false;
        }
        // SAFETY: Local IRQs are masked and M-mode owns LCOFI.
        unsafe {
            Mie::write(Clear(Mie::LCOFIE));
            Mip::write(Clear(Mip::LCOFIP));
        }
        true
    }
}

/// A single verified hardware performance counter on the current hart.
pub struct Counter {
    id: CounterId,
    width: u8,
    has_sscofpmf: bool,
}

impl !Send for Counter {}
impl !Sync for Counter {}

impl Counter {
    /// Returns this counter's architectural identifier.
    #[inline]
    pub const fn id(&self) -> CounterId {
        self.id
    }

    /// Returns this counter's writable bit width (`64` for fixed counters).
    #[inline]
    pub const fn width(&self) -> u8 {
        self.width
    }

    /// Reports whether this counter is currently counting (`mcountinhibit` bit clear).
    #[inline]
    pub fn is_counting(&self) -> bool {
        // SAFETY: `Counter` is constructed only after probing confirmed `mcountinhibit` exists.
        !unsafe { Mcountinhibit::read_unchecked() }.contains(self.id)
    }

    /// Programs the event selector (`mhpmevent` / `mhpmeventh`) for a programmable
    /// counter and masks any SoC-specific overflow interrupt until [`Self::start`].
    pub fn set_event(&self, event: u64) -> Result<()> {
        let CounterId::Hpm(counter) = self.id else {
            return Err(Error::NotSupported);
        };
        let irq = irq::disable_local();
        #[cfg(target_pointer_width = "32")]
        let previous_high = write_event_high(counter, event)?;
        // SAFETY: `.ex_table` handles optional event CSRs and RV32 high bits are handled above.
        if unsafe { machine::try_write_mhpmevent(counter, event as usize) }.is_err() {
            #[cfg(target_pointer_width = "32")]
            if let Some(previous) = previous_high {
                // SAFETY: Local IRQs are disabled and `mhpmeventh` was written above.
                let _ = unsafe { machine::try_write_mhpmeventh(counter, previous) };
            }
            return Err(Error::NotSupported);
        }
        if let Some(&control) = OVERFLOW_CONTROL.get() {
            // SAFETY: Installed overflow control matches confirmed platform hardware.
            unsafe { control.disable_interrupt(self.id, &irq) };
        }
        Ok(())
    }

    /// Clears this counter's Sscofpmf overflow flag if the hart supports Sscofpmf
    /// and no overflow interrupt is currently pending.
    pub fn clear_overflow_flag(&self) -> Result<()> {
        let CounterId::Hpm(counter) = self.id else {
            return Ok(());
        };
        if !self.has_sscofpmf {
            return Ok(());
        }
        let _irq = irq::disable_local();
        if Mip::read().get(Mip::LCOFIP) {
            return Ok(());
        }
        clear_of_bit(counter)
    }

    /// Writes a 64-bit value to this counter on the current hart.
    pub fn write_value(&self, value: u64) {
        let _irq = irq::disable_local();
        let _cycle = matches!(self.id, CounterId::Cycle).then(|| CYCLE_CONTROL.lock());
        // SAFETY: `Counter` verified this counter exists on the current hart;
        // local IRQs are disabled and `CY` is serialized.
        unsafe {
            match self.id {
                CounterId::Cycle => Mcycle::write(value),
                CounterId::InstructionsRetired => Minstret::write(value),
                CounterId::Hpm(counter) => machine::write_mhpmcounter(counter, value),
            }
        }
    }

    /// Starts counting on this counter.
    pub fn start(&self) -> Result<()> {
        let irq = irq::disable_local();
        let _cycle = matches!(self.id, CounterId::Cycle).then(|| CYCLE_CONTROL.lock());
        let overflow = OVERFLOW_CONTROL.get().copied();
        if let Some(control) = overflow {
            // SAFETY: Installed overflow control matches confirmed platform hardware.
            unsafe { control.prepare_start(self.id, &irq) };
        }
        // SAFETY: Local IRQs are disabled and `CY` is serialized.
        let result = unsafe { write_inhibit(self.id, false, &irq) };
        if result.is_err()
            && let Some(control) = overflow
        {
            // SAFETY: Roll back overflow interrupt delivery on start failure.
            unsafe { control.disable_interrupt(self.id, &irq) };
        }
        result
    }

    /// Stops counting on this counter.
    pub fn stop(&self) -> Result<()> {
        let irq = irq::disable_local();
        let _cycle = matches!(self.id, CounterId::Cycle).then(|| CYCLE_CONTROL.lock());
        // SAFETY: Local IRQs are disabled and `CY` is serialized.
        unsafe { write_inhibit(self.id, true, &irq)? };
        if let Some(&control) = OVERFLOW_CONTROL.get() {
            // SAFETY: Installed overflow control matches confirmed platform hardware.
            unsafe { control.disable_interrupt(self.id, &irq) };
        }
        Ok(())
    }
}

#[cfg(target_pointer_width = "32")]
fn write_event_high(counter: HpmCounter, event: u64) -> Result<Option<u32>> {
    // SAFETY: Local IRQs are disabled and `.ex_table` handles optional `mhpmeventh`.
    if let Ok(previous) = unsafe { machine::try_read_mhpmeventh(counter) } {
        let inhibited = unsafe { Mcountinhibit::try_read() }.map_err(|_| Error::NotSupported)?;
        if !inhibited.contains(CounterId::Hpm(counter)) {
            return Err(Error::NotSupported);
        }
        unsafe { machine::try_write_mhpmeventh(counter, (event >> 32) as u32) }
            .map_err(|_| Error::NotSupported)?;
        Ok(Some(previous))
    } else if event >> 32 != 0 {
        Err(Error::NotSupported)
    } else {
        Ok(None)
    }
}

fn clear_of_bit(counter: HpmCounter) -> Result<()> {
    // SAFETY: Caller keeps this counter inhibited and local IRQs masked.
    unsafe {
        #[cfg(target_pointer_width = "32")]
        {
            let value = machine::try_read_mhpmeventh(counter).map_err(|_| Error::NotSupported)?;
            machine::try_write_mhpmeventh(counter, value & !(1 << 31))
                .map_err(|_| Error::NotSupported)?;
        }
        #[cfg(target_pointer_width = "64")]
        {
            let value = machine::try_read_mhpmevent(counter).map_err(|_| Error::NotSupported)?;
            machine::try_write_mhpmevent(counter, value & !(1 << 63))
                .map_err(|_| Error::NotSupported)?;
        }
    }
    Ok(())
}

fn probe_machine_overflow_routing(_irq: &DisabledLocalIrqGuard) -> bool {
    let saved_deleg = Mideleg::read();
    let saved_ie = Mie::read().get(Mie::LCOFIE);
    // SAFETY: Local IRQs are masked; probe whether M-mode can own and enable LCOFI.
    unsafe {
        Mie::write(Clear(Mie::LCOFIE));
        Mideleg::write(InterruptSet::from_bits(
            saved_deleg.bits() & !PMU_OVERFLOW_BIT,
        ));
        Mie::write(Set(Mie::LCOFIE));
    }
    let routable = Mideleg::read().bits() & PMU_OVERFLOW_BIT == 0 && Mie::read().get(Mie::LCOFIE);
    // SAFETY: Restore original delegation and enable bits.
    unsafe {
        Mie::write(Clear(Mie::LCOFIE));
        Mideleg::write(saved_deleg);
        if saved_ie {
            Mie::write(Set(Mie::LCOFIE));
        }
    }
    routable
}

fn stop_programmable_locked(irq: &DisabledLocalIrqGuard) {
    // SAFETY: `.ex_table` handles absent `mcountinhibit` with local IRQs disabled.
    let _ = unsafe { Mcountinhibit::try_write(Set(InhibitedCounters::programmable())) };
    if let Some(&control) = OVERFLOW_CONTROL.get() {
        // SAFETY: Installed overflow control matches confirmed platform hardware.
        unsafe { control.reset_all(irq) };
    }
}

fn detect_widths(irq: &DisabledLocalIrqGuard) -> Result<[u8; 32]> {
    let _cycle = CYCLE_CONTROL.lock();
    let mut widths = [0; 32];
    // SAFETY: `.ex_table` handles absent `mcountinhibit` with local IRQs disabled.
    let Ok(original_inhibit) = (unsafe { Mcountinhibit::try_read() }) else {
        return Ok(widths);
    };
    for (index, width) in widths.iter_mut().enumerate() {
        if let Some(counter) = CounterId::new(index as u16) {
            *width = probe_counter_width(counter, original_inhibit.contains(counter), irq)?;
        }
    }
    Ok(widths)
}

fn probe_counter_width(
    counter: CounterId,
    was_stopped: bool,
    irq: &DisabledLocalIrqGuard,
) -> Result<u8> {
    // SAFETY: Local IRQs are masked, `CYCLE_CONTROL` is held, and `mcountinhibit` is readable.
    unsafe {
        if write_inhibit(counter, !was_stopped, irq).is_err() {
            return Ok(0);
        }
        if was_stopped {
            write_inhibit(counter, true, irq).map_err(|_| Error::Io)?;
        }
        let width = match counter {
            CounterId::Cycle | CounterId::InstructionsRetired => 64,
            CounterId::Hpm(hpm) => measure_stopped_mhpmcounter(hpm).unwrap_or(0),
        };
        if !was_stopped {
            write_inhibit(counter, false, irq).map_err(|_| Error::Io)?;
        }
        Ok(width)
    }
}

unsafe fn write_inhibit(
    counter: CounterId,
    inhibited: bool,
    _irq: &DisabledLocalIrqGuard,
) -> Result<()> {
    // SAFETY: Caller disabled local IRQs and serialized `CY`.
    unsafe {
        if inhibited {
            Mcountinhibit::try_write(Set(counter))
        } else {
            Mcountinhibit::try_write(Clear(counter))
        }
    }
    .map_err(|_| Error::NotSupported)?;
    // SAFETY: `mcountinhibit` write succeeded above.
    let current = unsafe { Mcountinhibit::try_read() }.map_err(|_| Error::NotSupported)?;
    if current.contains(counter) != inhibited {
        return Err(Error::NotSupported);
    }
    // QEMU 9.0 synchronizes fixed-counter inhibit transitions on the first
    // counter read after writing `mcountinhibit`.
    match counter {
        CounterId::Cycle => {
            let _ = Mcycle::read();
        }
        CounterId::InstructionsRetired => {
            let _ = Minstret::read();
        }
        CounterId::Hpm(_) => {}
    }
    Ok(())
}
