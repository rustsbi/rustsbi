//! Platform coldboot and warmboot orchestration: FDT discovery, board assembly, and SBI publication.

use runtime::{
    Result,
    boot::{BootInfo, ColdbootHandoff, DeviceTreeView},
    hart::{HartId, IsaExtensions, pmu::PerformanceMonitor},
    rustsbi::{LOGO, VERSION},
};

use crate::{
    board::{self, BootStage},
    console, driver, harts, logger, sbi,
};

/// Runs the shared coldboot sequence and returns the boot hart's handoff policy.
pub(crate) fn cold_boot(boot: &BootInfo) -> Result<ColdbootHandoff> {
    let fdt = boot.device_tree();

    harts::init(&fdt)?;
    let board = board::init(&fdt)?;
    board.early_init(BootStage::Cold)?;

    console::init(&fdt)?;
    logger::init()?;
    log_boot_banner(&fdt);

    let mut handoff = ColdbootHandoff::new(harts::extensions(HartId::current()));
    driver::core_devices::init(&fdt, &mut handoff)?;
    let reset = driver::reset::init(&fdt)?;
    let vendor = board.init(&fdt, &mut handoff)?;
    let rpmi = match driver::rpmi::init(&fdt, &mut handoff) {
        Ok(bus) => bus,
        Err(error) => {
            warn!("RPMI: initialization failed: {:?}", error);
            None
        }
    };
    let cppc = driver::cppc::init(&fdt, &mut handoff, rpmi);
    sbi::init(&fdt, reset, vendor, cppc)?;

    log_handoff_summary(boot);
    Ok(handoff)
}

/// Runs board warmboot setup and returns the current hart's FDT-declared ISA extensions.
pub(crate) fn warm_boot() -> Result<IsaExtensions> {
    board::current()?.early_init(BootStage::Warm)?;
    Ok(harts::extensions(HartId::current()))
}

fn log_boot_banner(fdt: &DeviceTreeView<'_>) {
    let model = fdt
        .root()
        .property("model")
        .and_then(|property| property.as_str())
        .unwrap_or("<unspecified>");

    info!("Hello RustSBI!");
    info!("RustSBI version {}", VERSION);
    LOGO.lines().for_each(|line| info!("{}", line));
    info!("{:<30}: {}", "Platform Name", model);
    if let Some(frequency) = harts::timebase_frequency_hz() {
        info!("{:<30}: {} Hz", "Platform Timebase Frequency", frequency);
    }
    info!("{:<30}: {}", "Platform HART Count", HartId::count());
}

fn log_handoff_summary(boot: &BootInfo) {
    for (index, range) in boot.ram_ranges().iter().enumerate() {
        info!(
            "{:<30}: 0x{:x} - 0x{:x}",
            if index == 0 { "Platform RAM" } else { "" },
            range.start().as_usize(),
            range.end().as_usize()
        );
    }

    let hart = HartId::current();
    let next_stage = boot.next_stage();
    let hw_counters = PerformanceMonitor::current().counters().count();
    info!("{:<30}: {}", "Boot HART ID", hart.raw());
    info!("{:<30}: {}", "Boot HART Hardware Counters", hw_counters);
    info!(
        "Redirecting hart {} to {:#016x} in {:?} mode.",
        hart.raw(),
        next_stage.entry.as_u64(),
        next_stage.mode
    );
}
