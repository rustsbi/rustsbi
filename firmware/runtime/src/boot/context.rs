//! Read-only boot metadata, startup configuration, and declarative next-stage handoff.

use alloc::{string::String, vec::Vec};
use riscv_csr_spec::standard::isa::values::status::Privilege;

use crate::{
    Error, Result,
    boot::DeviceTreeView,
    device_tree::BootDeviceTree,
    hart::{self, IsaExtensions},
    irq::DisabledLocalIrqGuard,
    memory::{LinkedImage, PhysAddr, PhysAddrRange, PhysicalMemoryMap},
    pmp::{PmpCapabilities, PmpLayout},
};

/// Validated target privilege mode and physical entry address for the next stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NextStageTarget {
    /// Target privilege mode.
    pub mode: Privilege,
    /// Target physical entry address.
    pub entry: PhysAddr,
}

/// Source of the next booting stage target supplied to [`BootConfig`].
#[derive(Clone, Copy)]
pub enum NextStageSource {
    /// OpenSBI `fw_dynamic`: decode `a2` and approve the target through `validate`.
    Dynamic {
        /// Policy check approving the decoded privilege mode and entry address.
        validate: fn(NextStageTarget) -> bool,
    },
    /// Fixed target for `fw_payload` or `fw_jump` builds.
    Static(NextStageTarget),
}

/// Static startup configuration supplied to Runtime's [`entry`](crate::entry) macro.
#[derive(Clone, Copy)]
pub struct BootConfig {
    /// Idempotent callback that takes the linker heap and registers the global allocator.
    pub init_heap: fn(),
    /// Embedded FDT address overriding incoming `a1`, if built with one.
    pub embedded_fdt: Option<PhysAddr>,
    /// Explicit destination buffer for the next-stage FDT; if `None`, reuses
    /// incoming FDT storage with Runtime's padding contract.
    pub next_stage_fdt: Option<PhysAddrRange>,
    /// Next-stage target selection mode.
    pub next_stage: NextStageSource,
}

/// Declarative coldboot handoff returned by firmware policy to finalize PMP,
/// supervisor memory, and the next-stage FDT.
pub struct ColdbootHandoff {
    pub(crate) isa_extensions: IsaExtensions,
    pmp_deny: Vec<PhysAddrRange>,
    hidden_fdt_nodes: Vec<String>,
    firmware_alias_offset: Option<u64>,
}

impl ColdbootHandoff {
    /// Creates a handoff carrying the boot hart's FDT-declared ISA extensions.
    pub fn new(isa_extensions: IsaExtensions) -> Self {
        Self {
            isa_extensions,
            pmp_deny: Vec::new(),
            hidden_fdt_nodes: Vec::new(),
            firmware_alias_offset: None,
        }
    }

    /// Minimum PMP alignment in bytes on the boot hart.
    ///
    /// Returns [`Error::InvalidState`] before capability discovery.
    pub fn pmp_granularity(&self) -> Result<u64> {
        Ok(PmpCapabilities::current()?.granularity())
    }

    /// Checks the range against this hart's grain and address width before
    /// recording it. Only board policy can authorize a larger window.
    /// Finalization checks firmware and alias overlap and the total slot budget.
    /// An invalid range leaves the handoff unchanged.
    pub fn try_deny_pmp(&mut self, range: PhysAddrRange) -> Result<()> {
        PmpCapabilities::current()?.validate_range(range)?;
        self.deny_pmp(range);
        Ok(())
    }

    /// Records an S/U-mode deny range, deferring validation to finalization.
    pub fn deny_pmp(&mut self, range: PhysAddrRange) {
        self.pmp_deny.push(range);
    }

    /// Omits the absolute FDT node `path` from the next-stage device tree.
    pub fn hide_fdt_node(&mut self, path: impl Into<String>) {
        self.hidden_fdt_nodes.push(path.into());
    }

    /// Protects an additional physical alias of the firmware image at `offset`.
    pub fn protect_firmware_alias(&mut self, offset: u64) {
        self.firmware_alias_offset = Some(offset);
    }
}

/// Read-only coldboot metadata exposed by Runtime to firmware policy.
pub struct BootInfo {
    device_tree: BootDeviceTree,
    memory: PhysicalMemoryMap,
    next_stage: NextStageTarget,
}

impl !Send for BootInfo {}
impl !Sync for BootInfo {}

impl BootInfo {
    pub(super) fn new(
        device_tree: BootDeviceTree,
        memory: PhysicalMemoryMap,
        next_stage: NextStageTarget,
    ) -> Self {
        Self {
            device_tree,
            memory,
            next_stage,
        }
    }

    /// Borrows a read-only view of the validated boot device tree.
    pub fn device_tree(&self) -> DeviceTreeView<'_> {
        self.device_tree.view()
    }

    /// Returns the validated, normalized physical RAM ranges from the boot FDT.
    pub fn ram_ranges(&self) -> &[PhysAddrRange] {
        self.memory.ram_ranges()
    }

    /// Returns the validated next-stage privilege mode and physical entry address.
    pub const fn next_stage(&self) -> NextStageTarget {
        self.next_stage
    }

    /// Finalizes coldboot isolation and next-stage handoff from `handoff`.
    pub(super) fn finalize(
        self,
        handoff: &ColdbootHandoff,
        irq: &DisabledLocalIrqGuard,
    ) -> Result<()> {
        for path in &handoff.hidden_fdt_nodes {
            if !path.starts_with('/') || path == "/" || path.as_bytes().contains(&0) {
                return Err(Error::InvalidParam);
            }
        }

        let rodata_start = LinkedImage::current()?.rodata_start();
        let (layout, extra_denied) = PmpLayout::plan(
            &self.memory,
            rodata_start,
            &handoff.pmp_deny,
            handoff.firmware_alias_offset,
        )?;
        // SAFETY: Coldboot owns the PMP prefix and TOR bounds. Startup trap
        // recovery is installed, IRQs are masked, MPRV is clear, and errors
        // stop coldboot.
        unsafe { layout.publish(irq)? };

        let mapped_rom = self.device_tree.mapped_rom()?;
        let supervisor_map = self.memory.supervisor_map(mapped_rom, &extra_denied)?;
        supervisor_map.publish()?;

        let hidden_paths: Vec<&str> = handoff
            .hidden_fdt_nodes
            .iter()
            .map(String::as_str)
            .collect();
        let next_stage_fdt_address = self
            .device_tree
            .write_next_stage_fdt(self.memory.firmware_range(), &hidden_paths)?;

        // SAFETY: `BootInfo` is `!Send + !Sync` and holds the validated target
        // on the elected coldboot hart before initial handoff.
        unsafe {
            hart::stage_boot_entry(
                self.next_stage.mode,
                self.next_stage.entry,
                next_stage_fdt_address.as_usize(),
            )?;
        }
        Ok(())
    }
}
