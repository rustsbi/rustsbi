//! Platform coldboot and warmboot orchestration: FDT discovery, board assembly, and SBI publication.

mod core_devices;
mod harts;

use alloc::{string::ToString, vec::Vec};
use runtime::{
    Result,
    boot::{BootInfo, ColdbootHandoff},
    hart::{HartId, IsaExtensions, pmu::PerformanceMonitor},
    rustsbi::{LOGO, VERSION},
};

use crate::{
    board,
    driver::{console as console_driver, reset as reset_driver},
    sbi::{self, console::Console, logger::Logger, pmu},
};

pub(crate) use harts::instruction_alignment;

/// Runs the shared coldboot sequence and returns the boot hart's handoff policy.
pub(crate) fn cold_boot(boot: &BootInfo) -> Result<ColdbootHandoff> {
    let next_stage = boot.next_stage();
    let fdt = boot.device_tree();
    let timebase_frequency_hz = harts::describe(&fdt)?;
    let model = fdt
        .root()
        .property("model")
        .and_then(|property| property.as_str())
        .unwrap_or("<unspecified>")
        .to_string();
    let board = board::select(&fdt)?;
    let console_desc = console_driver::select(&fdt)?;
    let reset_desc = reset_driver::describe(&fdt, timebase_frequency_hz)?;
    let core_devices = core_devices::describe(&fdt)?;
    let pmu_events = pmu::describe_event_map(&fdt)?;

    let firmware_alias_offset = board.early_init(core_devices.uses_plmt_timer())?;

    if let Some(console) = console_desc.map(console_driver::Desc::init).transpose()? {
        Console::init(console)?;
    }
    Logger::init()?;
    info!("Hello RustSBI!");
    info!("RustSBI version {}", VERSION);
    LOGO.lines().for_each(|line| info!("{}", line));
    info!("{:<30}: {}", "Platform Name", model);
    if let Some(frequency) = timebase_frequency_hz {
        info!("{:<30}: {} Hz", "Platform Timebase Frequency", frequency);
    }
    info!("{:<30}: {}", "Platform HART Count", HartId::count());

    let mut pmp_deny = Vec::new();
    let mut hidden_fdt_nodes = Vec::new();
    core_devices::init(core_devices, &model, &mut pmp_deny, &mut hidden_fdt_nodes)?;
    let reset = reset_desc.map(reset_driver::Desc::init).transpose()?;

    let vendor = board.init(&fdt, &mut pmp_deny)?;
    board::publish(board)?;
    sbi::init(pmu_events, reset, vendor)?;

    for (index, range) in boot.ram_ranges().iter().enumerate() {
        info!(
            "{:<30}: 0x{:x} - 0x{:x}",
            if index == 0 { "Platform RAM" } else { "" },
            range.start().as_usize(),
            range.end().as_usize()
        );
    }

    let hart = HartId::current();
    info!("{:<30}: {}", "Boot HART ID", hart.raw());
    let hw_counters = PerformanceMonitor::current().counters().count();
    info!("{:<30}: {}", "Boot HART Hardware Counters", hw_counters);
    info!(
        "Redirecting hart {} to {:#016x} in {:?} mode.",
        hart.raw(),
        next_stage.entry.as_u64(),
        next_stage.mode
    );
    Ok(ColdbootHandoff {
        isa_extensions: harts::extensions(hart),
        pmp_deny,
        firmware_alias_offset,
        hidden_fdt_nodes,
    })
}

/// Runs board warmboot setup and returns the current hart's FDT-declared ISA extensions.
pub(crate) fn warm_boot() -> Result<IsaExtensions> {
    board::current()?.warm_init()?;
    Ok(harts::extensions(HartId::current()))
}
