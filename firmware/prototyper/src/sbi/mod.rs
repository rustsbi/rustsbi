//! SBI extension implementations and the platform's published dispatcher.
//!
//! Runtime calls the dispatcher through the original RustSBI trait.

use alloc::boxed::Box;
use runtime::{
    Result,
    rustsbi::{self, RustSBI},
};

use crate::driver::reset::ResetDevice;

pub(crate) mod console;
mod cppc;
mod dbtr;
mod fwft;
mod hsm;
mod ipi;
pub(crate) mod logger;
mod mpxy;
pub(crate) mod pmu;
mod reset;
mod rfence;
mod shmem;
mod sse;
mod sta;
mod suspend;
mod timer;
pub(crate) mod vendor;

use console::{Console, SbiConsole};
use cppc::SbiCppc;
use dbtr::SbiDbtr;
use fwft::SbiFwft;
use hsm::SbiHsm;
use ipi::SbiIpi;
use mpxy::SbiMpxy;
use pmu::SbiPmu;
use reset::SbiReset;
use rfence::SbiRfence;
use sse::SbiSse;
use sta::SbiSta;
use suspend::SbiSuspend;
use timer::SbiTimer;

/// The SBI extensions provided by the firmware.
#[runtime::sbi_policy]
#[derive(RustSBI)]
#[rustsbi(dynamic, crate = rustsbi)]
struct SbiDispatcher {
    #[rustsbi(console)]
    console: Option<SbiConsole>,
    #[rustsbi(cppc)]
    cppc: SbiCppc,
    #[rustsbi(dbtr)]
    dbtr: SbiDbtr,
    #[rustsbi(fwft)]
    fwft: SbiFwft,
    #[rustsbi(ipi)]
    ipi: Option<SbiIpi>,
    #[rustsbi(hsm)]
    hsm: Option<SbiHsm>,
    #[rustsbi(susp)]
    susp: Option<SbiSuspend>,
    #[rustsbi(fence)]
    rfence: Option<SbiRfence>,
    #[rustsbi(timer)]
    timer: SbiTimer,
    #[rustsbi(reset)]
    reset: Option<SbiReset>,
    #[rustsbi(pmu)]
    pmu: SbiPmu,
    #[rustsbi(sta)]
    sta: SbiSta,
    #[rustsbi(sse)]
    sse: Option<SbiSse>,
    #[rustsbi(mpxy)]
    mpxy: SbiMpxy,
    #[rustsbi(vendor)]
    vendor: Option<vendor::Vendor>,
}

/// Publishes the SBI services after their Runtime devices are initialized.
pub(crate) fn init(
    pmu_events: pmu::EventMap,
    reset: Option<Box<dyn ResetDevice>>,
    vendor: Option<vendor::Vendor>,
) -> Result<()> {
    let pmu = pmu::init(pmu_events)?;
    let console = Console::get().map(SbiConsole::new);
    let reset = reset.map(SbiReset::new);
    let (ipi, hsm, susp, rfence, sse) = if let Some(ipi_service) = runtime::ipi::get() {
        (
            Some(SbiIpi::init(ipi_service)?),
            Some(SbiHsm),
            Some(SbiSuspend),
            Some(SbiRfence::init(ipi_service)?),
            Some(SbiSse::new(ipi_service)?),
        )
    } else {
        (None, None, None, None, None)
    };
    SbiDispatcher {
        console,
        cppc: SbiCppc,
        dbtr: SbiDbtr::new(),
        fwft: SbiFwft,
        ipi,
        hsm,
        susp,
        rfence,
        timer: SbiTimer,
        reset,
        pmu,
        sta: SbiSta,
        sse,
        mpxy: SbiMpxy::new(),
        vendor,
    }
    .publish()
}
