//! SBI extension implementations and the platform's published dispatcher.
//!
//! Runtime calls the dispatcher through the original RustSBI trait.

use alloc::boxed::Box;
use runtime::{
    Result,
    boot::DeviceTreeView,
    rustsbi::{self, RustSBI},
};

use crate::{
    board::VendorDevices,
    console as platform_console,
    driver::{cppc::CppcBackend, reset::ResetDevice},
};

mod console;
mod cppc;
mod dbtr;
mod fwft;
mod hsm;
mod ipi;
mod mpxy;
mod pmu;
mod reset;
mod rfence;
mod shmem;
mod sse;
mod sta;
mod suspend;
mod timer;
mod vendor;

use console::SbiConsole;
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
use vendor::SbiVendor;

/// The SBI extensions provided by the firmware.
#[runtime::sbi_policy]
#[derive(RustSBI)]
#[rustsbi(dynamic, crate = rustsbi)]
struct SbiDispatcher {
    #[rustsbi(console)]
    console: Option<SbiConsole>,
    #[rustsbi(cppc)]
    cppc: Option<SbiCppc>,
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
    vendor: Option<SbiVendor>,
}

/// Publishes the SBI services after their Runtime devices are initialized.
pub(crate) fn init(
    fdt: &DeviceTreeView<'_>,
    reset: Option<Box<dyn ResetDevice>>,
    vendor_devices: Option<VendorDevices>,
    cppc: Option<Box<dyn CppcBackend>>,
) -> Result<()> {
    let pmu = SbiPmu::init(fdt)?;
    let console = platform_console::get().map(SbiConsole::new);
    let reset = reset.map(SbiReset::new);
    let vendor = vendor_devices.map(SbiVendor::new);
    let (ipi, hsm, susp, rfence, sse) = if runtime::ipi::is_available() {
        (
            Some(SbiIpi::init()?),
            Some(SbiHsm),
            Some(SbiSuspend),
            Some(SbiRfence::init()?),
            Some(SbiSse::init()?),
        )
    } else {
        (None, None, None, None, None)
    };
    SbiDispatcher {
        console,
        cppc: cppc.map(SbiCppc::new),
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
