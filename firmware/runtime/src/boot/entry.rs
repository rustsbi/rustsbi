//! Per-hart boot orchestration: early bootstrap, coldboot/warmboot setup, and reset entry.

use csr::{
    Read,
    standard::isa::{privileged::machine::Misa, values::status::Privilege},
};

use super::{
    BootConfig, BootInfo, ColdbootHandoff, NextStageSource, NextStageTarget,
    dynamic::DynamicInfo,
    stack::{BootStack, init_topology_and_memory},
    supervisor,
};
use crate::{
    Error, Result,
    device_tree::BootDeviceTree,
    hart::{self, IsaExtensions, fence, pmu},
    instruction, ipi,
    irq::DisabledLocalIrqGuard,
    memory::{MmioAllocator, PhysAddr, PhysAddrRange, PhysicalMemoryMap},
    pmp::PmpLayout,
    sync::{Once, SpinLock},
    timer, trap,
};

type ColdbootFn = fn(&BootInfo) -> ColdbootHandoff;
type WarmbootFn = fn() -> IsaExtensions;

/// Raw architectural entry arguments forwarded from `_start`.
#[derive(Clone, Copy)]
pub struct BootArgs {
    /// Current hart hardware identifier (`mhartid`).
    pub hart_id: usize,
    /// Incoming 8-byte-aligned FDT (`a1`) in stable, readable RAM outside
    /// Rust allocations. With an embedded FDT, only the header is read for
    /// buffer reuse, and an explicit destination makes `a1` unused.
    pub fdt_address: usize,
    /// For dynamic boot, a stable, word-aligned `fw_dynamic` record (`a2`)
    /// in readable RAM outside Rust allocations (five words for v1, six for v2).
    pub dynamic_info_address: usize,
}

struct ColdbootInputs {
    device_tree: BootDeviceTree,
    memory: PhysicalMemoryMap,
    next_stage: NextStageTarget,
    dynamic_record_range: Option<PhysAddrRange>,
}

static COLDBOOT_INPUTS: SpinLock<Option<ColdbootInputs>> = SpinLock::new(None);
static WARMBOOT: Once<WarmbootFn> = Once::new();

/// Attempts to elect the current hart as the coldboot hart under `BOOT_LOCK`.
///
/// # Safety
///
/// Called only by Runtime's `#[entry]` startup sequence under `BOOT_LOCK`
/// after relocation and BSS initialization, in M-mode with interrupts
/// masked, `MPRV` clear, `tp == 0` and an exclusive `boot_stack` with its
/// top 16 bytes reserved for the hart header. The loader must supply
/// [`BootArgs`] for the selected mode, one `SIZE`-byte stack after the linked
/// image per secondary hart and an authorized next-stage entry and mode.
/// The requested FDT destination (or incoming FDT plus 1024 bytes) must be
/// exclusive writable RAM outside firmware, live objects and the next stage.
/// The selected FDT must describe actual memory and devices, including
/// reservations for addressable aliases and non-trapping MMIO mappings.
pub unsafe fn bootstrap_boot_hart<const SIZE: usize>(
    boot_stack: &'static BootStack<SIZE>,
    capacity: usize,
    args: BootArgs,
    config: BootConfig,
) -> Result<bool> {
    crate::heap::ensure_registered(config.init_heap)?;

    let dynamic_info = match config.next_stage {
        // SAFETY: Entry contract supplies a stable, version-sized fw_dynamic record.
        NextStageSource::Dynamic { .. } => {
            Some(unsafe { DynamicInfo::read(PhysAddr::new(args.dynamic_info_address)) })
        }
        NextStageSource::Jump(_) | NextStageSource::Payload(_) => None,
    };

    let designated_hart = dynamic_info
        .as_ref()
        .and_then(|res| res.as_ref().ok())
        .and_then(|info| info.boot_hart());
    if designated_hart.is_some_and(|hart| hart != args.hart_id) {
        return Ok(false);
    }

    // SAFETY: Entry supplies stable, readable external FDT data when used.
    let device_tree = unsafe {
        BootDeviceTree::from_boot_args(
            PhysAddr::new(args.fdt_address),
            config.embedded_fdt,
            config.next_stage_fdt,
        )?
    };
    if designated_hart.is_none() && !hart_is_enabled(&device_tree, args.hart_id)? {
        return Ok(false);
    }

    let (next_stage, dynamic_record_range) = resolve_next_stage(config.next_stage, dynamic_info)?;

    // SAFETY: Caller holds BOOT_LOCK, owns `boot_stack`, and loader provides RAM for stacks.
    let memory = unsafe {
        init_topology_and_memory(
            boot_stack,
            capacity,
            &device_tree,
            next_stage.entry,
            dynamic_record_range,
        )?
    };

    if let NextStageSource::Payload(image) = config.next_stage
        && (image.range.overlaps(memory.firmware_range())
            || image.range.overlaps(device_tree.destination()))
    {
        return Err(Error::Denied);
    }

    *COLDBOOT_INPUTS.lock() = Some(ColdbootInputs {
        device_tree,
        memory,
        next_stage,
        dynamic_record_range,
    });
    Ok(true)
}

fn hart_is_enabled(device_tree: &BootDeviceTree, hart_id: usize) -> Result<bool> {
    let view = device_tree.view();
    let mut enabled = false;
    for id in view.hart_ids()? {
        enabled |= id? == hart_id;
    }
    Ok(enabled)
}

fn resolve_next_stage(
    source: NextStageSource,
    dynamic_info: Option<Result<DynamicInfo>>,
) -> Result<(NextStageTarget, Option<PhysAddrRange>)> {
    let entry = match source {
        NextStageSource::Jump(entry) => entry,
        NextStageSource::Payload(image) => image.range.start(),
        NextStageSource::Dynamic { validate } => {
            let info = dynamic_info.expect("dynamic info read ran")?;
            let target = info.next_stage()?;
            if !validate(target) {
                return Err(Error::InvalidParam);
            }
            return Ok((target, Some(info.record_range())));
        }
    };
    Ok((
        NextStageTarget {
            mode: Privilege::Supervisor,
            entry,
        },
        None,
    ))
}

/// Runs Runtime's coldboot or loader warmboot sequence on the current hart,
/// then enters the staged next stage or parks in M-mode.
///
/// # Safety
///
/// Called only by `#[entry]` on a hart with its own `sp` and `tp` initialized,
/// local interrupts disabled, `MPRV` clear, and `mscratch` zero.
pub unsafe fn boot_hart(is_boot_hart: bool, cold_boot: ColdbootFn, warm_boot: WarmbootFn) -> ! {
    // SAFETY: Startup gives this hart its own stack and `tp` with local IRQs disabled.
    let irq = unsafe { DisabledLocalIrqGuard::assume_disabled() };
    // SAFETY: Entry invariants hold for coldboot/warmboot and stage handoff.
    unsafe {
        if is_boot_hart {
            run_coldboot(cold_boot, warm_boot, &irq);
        } else {
            run_warmboot(&irq);
        }
        hart::enter_park_loop()
    }
}

unsafe fn run_coldboot(cold_boot: ColdbootFn, warm_boot: WarmbootFn, irq: &DisabledLocalIrqGuard) {
    let inputs = COLDBOOT_INPUTS
        .lock()
        .take()
        .expect("coldboot inputs consumed once");
    // SAFETY: Coldboot owns this hart's trap state and MMIO allocator.
    unsafe {
        install_trap_and_isa(irq);
        let mut mmio_excluded = inputs
            .device_tree
            .mapped_rom()
            .expect("failed to read mapped ROM ranges from boot FDT");
        mmio_excluded.push(inputs.device_tree.source_range());
        if let Some(dynamic_range) = inputs.dynamic_record_range {
            mmio_excluded.push(dynamic_range);
        }
        // SAFETY: RAM covers firmware, stacks and the outgoing FDT. The entry
        // contract supplies the device mappings and reserves reachable aliases.
        MmioAllocator::open(inputs.memory.available_mmio_space(&mmio_excluded));
    }
    pmu::init_current(irq).expect("coldboot PMU initialization failed");

    let boot_info = BootInfo::new(inputs.device_tree, inputs.memory, inputs.next_stage);
    let handoff = cold_boot(&boot_info);
    MmioAllocator::close();
    hart::apply_declared_isa(handoff.isa_extensions);

    boot_info
        .finalize(&handoff, irq)
        .expect("coldboot finalization failed");

    // SAFETY: Coldboot finalized PMP and platform state with local IRQs masked.
    unsafe { configure_hart_runtime(handoff.isa_extensions, irq) };
    WARMBOOT.call_once(|| warm_boot);
}

unsafe fn run_warmboot(irq: &DisabledLocalIrqGuard) {
    // SAFETY: Warmboot owns this hart's trap state with local IRQs masked.
    unsafe { install_trap_and_isa(irq) };
    let warm_boot = loop {
        if let Some(&entry) = WARMBOOT.get() {
            break entry;
        }
        core::hint::spin_loop();
    };
    let isa_extensions = warm_boot();
    hart::apply_declared_isa(isa_extensions);
    // SAFETY: Startup trap recovery is installed and IRQs remain masked. This
    // hart owns its PMP prefix and TOR bounds, stays in M-mode with MPRV clear,
    // and stops if PMP programming fails.
    unsafe {
        PmpLayout::get()
            .expect("PMP layout published during coldboot")
            .apply_current_hart(irq)
            .expect("could not apply PMP layout on warmboot hart");
    }
    pmu::init_current(irq).expect("warmboot PMU initialization failed");

    // SAFETY: Warmboot entry returned per-hart ISA extensions with local IRQs still masked.
    unsafe { configure_hart_runtime(isa_extensions, irq) };
}

unsafe fn install_trap_and_isa(irq: &DisabledLocalIrqGuard) {
    hart::init_current_isa(Misa::read());
    // SAFETY: Startup owns trap state and provides a Runtime stack and `tp`.
    unsafe { trap::install_for_startup(irq) }.expect("could not install the startup trap entry");
}

unsafe fn configure_hart_runtime(isa_extensions: IsaExtensions, irq: &DisabledLocalIrqGuard) {
    // SAFETY: Startup owns this hart's supervisor/hypervisor CSRs with local IRQs masked.
    unsafe {
        supervisor::apply_current_hart(isa_extensions, irq, ipi::uses_imsic())
            .expect("could not initialize supervisor state");
        fence::init_current_hypervisor(irq);
    }
    timer::init_hart(irq).expect("could not initialize hart timer");
    if timer::is_available() {
        timer::set_deadline(u64::MAX).expect("could not cancel hart timer deadline");
    }
    if let Some(ipi) = ipi::get() {
        ipi.init_hart(irq).expect("could not initialize hart IPI");
    }
}

/// Entry trampoline for a hart released from hardware reset without a loader handoff.
#[unsafe(naked)]
pub(crate) unsafe extern "C" fn reset_hart_entry(
    prepare_memory: unsafe extern "C" fn(),
    post_reset: Option<unsafe extern "C" fn()>,
) -> ! {
    core::arch::naked_asm!(
        ".balign 4",
        "csrw mie, zero",
        "csrci mstatus, 8",
        "mv tp, zero",
        ".option push",
        ".option norelax",
        "lla t0, {halt}",
        ".option pop",
        "csrw mtvec, t0",
        "csrw mscratch, zero",
        "mv s0, a1",
        "jalr a0",
        "call {locate}",
        "mv a0, s0",
        "tail {boot_reset}",
        halt = sym instruction::halt_hart,
        locate = sym hart::locate_stack,
        boot_reset = sym boot_reset_hart,
    );
}

unsafe extern "C" fn boot_reset_hart(post_reset: Option<unsafe extern "C" fn()>) -> ! {
    // SAFETY: `reset_hart_entry` installed this hart's `sp`/`tp` and masked interrupts.
    let irq = unsafe { DisabledLocalIrqGuard::assume_disabled() };
    if let Some(post_reset) = post_reset {
        // SAFETY: Caller supplied a valid post-reset hook for this SoC's reset path.
        unsafe { post_reset() };
    }
    // SAFETY: Reset warmboot owns this hart's startup state and enters or parks.
    unsafe {
        run_warmboot(&irq);
        hart::enter_park_loop()
    }
}
