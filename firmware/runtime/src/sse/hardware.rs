//! Runtime routing for the architectural SSE event sources.

use csr::{
    Clear, Read, Set, Write,
    standard::isa::{
        privileged::{
            machine::{self, Menvcfg, Mideleg, Mie, Mip},
            supervisor::Scountovf,
        },
        values::trap::{Interrupt, InterruptSet},
    },
};

use super::EventContext;
use crate::{fwft, rustsbi::spec::fwft::feature_type};

const PMU_BIT: usize = 1 << Interrupt::CounterOverflow.code();

#[derive(Clone, Copy, Default)]
pub(super) struct Features {
    pub(super) landing_pad: bool,
    pub(super) double_trap: bool,
}

impl Features {
    pub(super) fn detect() -> Self {
        Self {
            landing_pad: fwft::get(feature_type::LANDING_PAD as u32).is_ok(),
            double_trap: fwft::get(feature_type::DOUBLE_TRAP as u32).is_ok(),
        }
    }
}

pub(super) fn double_trap_enabled() -> bool {
    // SAFETY: Trap dispatch has recovery active and masks local interrupts.
    unsafe { machine::try_read_menvcfg_bit(Menvcfg::DTE) }.unwrap_or(false)
}

impl EventContext<'_> {
    /// Probes whether an Sscofpmf hart can deliver PMU overflow interrupts to M-mode.
    pub fn can_receive_pmu_overflow(&self) -> bool {
        // SAFETY: The event context masks local interrupts and the readiness check guards CSR recovery.
        if !crate::recovery::is_ready() || unsafe { Scountovf::try_read() }.is_err() {
            return false;
        }
        // Check that the interrupt can be enabled in M-mode. This probe preserves
        // the previous routing, enable and pending state.
        let delegation = Mideleg::read();
        let enabled = Mie::read().get(Mie::LCOFIE);
        self.set_pmu_overflow_delegated(false);
        self.enable_pmu();
        let routable = Mideleg::read().bits() & PMU_BIT == 0 && Mie::read().get(Mie::LCOFIE);
        mask_pmu();
        // SAFETY: Only this hart can change its delegation and the event context keeps MIE clear.
        unsafe { Mideleg::write(delegation) };
        if enabled {
            self.enable_pmu();
        }
        routable
    }

    /// Masks the local PMU overflow interrupt and sets its supervisor delegation bit.
    pub fn set_pmu_overflow_delegated(&self, delegated: bool) {
        let delegation = Mideleg::read().bits() & !PMU_BIT;
        let pmu = if delegated { PMU_BIT } else { 0 };
        mask_pmu();
        // SAFETY: The event context excludes local interrupts and only PMU delegation changes.
        unsafe { Mideleg::write(InterruptSet::from_bits(delegation | pmu)) };
    }

    /// Enables the local PMU overflow interrupt.
    pub fn enable_pmu(&self) {
        // SAFETY: The event context excludes local machine interrupts.
        unsafe { Mie::write(Set(Mie::LCOFIE)) };
    }

    /// Masks and acknowledges the local PMU overflow interrupt.
    pub fn disable_pmu(&self) {
        mask_pmu();
        // SAFETY: The event context excludes local interrupts. Clearing LCOFIP
        // acknowledges the IRQ without clearing the flags visible in scountovf.
        unsafe { Mip::write(Clear(Mip::LCOFIP)) };
    }
}

fn mask_pmu() {
    // SAFETY: The caller owns this hart's PMU interrupt with local interrupts disabled.
    unsafe { Mie::write(Clear(Mie::LCOFIE)) };
}
