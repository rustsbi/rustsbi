//! Sophgo SG2042 (T-Head C920) capability, PMU overflow CSRs, and TLB-flush erratum.

use csr::{
    Clear, Set, Write,
    standard::isa::privileged::machine::HardwareCounter,
    vendor::thead::{Mcounterinten, Mcounterof, Mcounterwen},
};

use super::super::{Soc, matches_root};
use crate::{
    Result,
    boot::DeviceTreeView,
    hart::pmu::{self, OverflowControl},
    irq::{self, DisabledLocalIrqGuard},
};

/// Capability recognized for a Sophgo SG2042 (`sophgo,sg2042`) RV64 SoC.
#[derive(Clone, Copy)]
pub struct SophgoSg2042Soc {
    _private: (),
}

impl Soc for SophgoSg2042Soc {
    fn detect(fdt: &DeviceTreeView<'_>) -> Result<Option<Self>> {
        Ok(
            (cfg!(target_arch = "riscv64") && matches_root(fdt, &["sophgo,sg2042"]))
                .then_some(Self { _private: () }),
        )
    }
}

impl SophgoSg2042Soc {
    /// Installs the C9xx TLB-flush erratum trap vector on the current RV64 SG2042 hart.
    pub fn install_tlb_erratum(self) -> Result<()> {
        let irq = irq::disable_local();
        #[cfg(target_arch = "riscv64")]
        {
            // SAFETY: Startup owns `mtvec` with local interrupts masked; the
            // prologue preserves registers and jumps to Runtime's trap entry.
            unsafe { crate::trap::install_erratum_vector(c9xx_tlb_flush_entry, &irq) }
        }
        #[cfg(not(target_arch = "riscv64"))]
        {
            let _ = irq;
            Err(crate::Error::NotSupported)
        }
    }

    /// Registers SG2042's T-Head C920 PMU overflow CSR control with Runtime's PMU
    /// subsystem and clears overflow state on the current hart.
    pub fn install_pmu_overflow_control(self) -> Result<()> {
        // SAFETY: Coldboot confirmed an RV64 SG2042 T-Head C920 core.
        unsafe { pmu::install_overflow_control(&SG2042_OVERFLOW_CONTROL) }
    }
}

struct Sg2042OverflowControl;

static SG2042_OVERFLOW_CONTROL: Sg2042OverflowControl = Sg2042OverflowControl;

impl OverflowControl for Sg2042OverflowControl {
    unsafe fn reset_all(&self, _irq: &DisabledLocalIrqGuard) {
        // SAFETY: Registered only after confirming RV64 SG2042 T-Head C920.
        unsafe {
            Mcounterinten::write(0usize);
            Mcounterof::write(0usize);
        }
    }

    unsafe fn prepare_start(&self, counter: HardwareCounter, _irq: &DisabledLocalIrqGuard) {
        // SAFETY: Registered only after confirming RV64 SG2042 T-Head C920.
        unsafe {
            Mcounterof::write(Clear(counter));
            Mcounterwen::write(Set(counter));
            Mcounterinten::write(Set(counter));
        }
    }

    unsafe fn disable_interrupt(&self, counter: HardwareCounter, _irq: &DisabledLocalIrqGuard) {
        // SAFETY: Registered only after confirming RV64 SG2042 T-Head C920.
        unsafe {
            Mcounterinten::write(Clear(counter));
        }
    }
}

#[cfg(target_arch = "riscv64")]
#[unsafe(naked)]
#[unsafe(link_section = ".text.trap")]
unsafe extern "C" fn c9xx_tlb_flush_entry() {
    core::arch::naked_asm!(
        ".balign 4",
        "sfence.vma zero, t0",
        "j {entry}",
        entry = sym crate::trap::entry::trap_entry,
    );
}
