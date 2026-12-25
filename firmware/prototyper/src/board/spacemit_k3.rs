//! K3 AP cluster reset vectors and first-start power control.
//!
//! [OpenSBI platform setup](https://github.com/riscv-software-src/opensbi/blob/157b2a429811111a83b1c9c38bd5a0355c38fceb/platform/generic/spacemit/k3.c)
//! and [HSM driver](https://github.com/riscv-software-src/opensbi/blob/157b2a429811111a83b1c9c38bd5a0355c38fceb/lib/utils/hsm/fdt_hsm_spacemit.c).

use super::{Board, BootStage, VendorDevices};
use crate::driver::cci::Cci550;
use alloc::boxed::Box;
use runtime::{
    Error, Result,
    boot::{ColdbootHandoff, DeviceTreeView},
    hart::{
        HartId,
        wakeup::{self, ResetWakeupDevice},
    },
    memory::{MmioRegion, io_barrier},
    soc::spacemit::SpacemitK3Soc,
};

// Four clusters, each with four harts. C2 and C3 use non-contiguous banks.
const RESET_VECTOR: [usize; 4] = [0x1b0, 0x2b0, 0x3e8, 0x260];
const CLUSTER_IDLE: [usize; 16] = [
    0x120, 0x0e4, 0x150, 0x154, 0x314, 0x318, 0x31c, 0x320, 0x350, 0x354, 0x358, 0x35c, 0x21c,
    0x220, 0x224, 0x228,
];
const CORE_IDLE: [usize; 16] = [
    0x124, 0x128, 0x160, 0x164, 0x304, 0x308, 0x30c, 0x310, 0x340, 0x344, 0x348, 0x34c, 0x20c,
    0x210, 0x214, 0x218,
];
const WAKEUP_BASE: [usize; 4] = [0x12c, 0x324, 0x360, 0x22c];
const CLUSTER_POWER_DOWN: u32 = 0x8f;
const CORE_POWER_DOWN: u32 = 0x1f;

pub(super) struct SpacemitK3(pub(super) SpacemitK3Soc);

impl Board for SpacemitK3 {
    fn early_init(&self, stage: BootStage) -> Result<()> {
        if stage == BootStage::Cold {
            self.0.init_hart();
        }
        Ok(())
    }

    fn init(
        &self,
        fdt: &DeviceTreeView<'_>,
        handoff: &mut ColdbootHandoff,
    ) -> Result<Option<VendorDevices>> {
        if runtime::ipi::uses_imsic() {
            let topology = crate::driver::core_devices::aia_topology(fdt)?;
            if let (Some(aplic), Some(supervisor), Some(count)) = (
                topology.machine_aplic,
                topology.supervisor_imsic,
                topology.delegated_sources,
            ) {
                super::qemu_virt::delegate_aplic(aplic, topology.machine_imsic, supervisor, count)?;
                handoff.deny_pmp(aplic.as_range());
            }
        }
        let wake = HartWakeup(MmioRegion::acquire(self.0.apmu()?)?);
        let ciu = MmioRegion::acquire(self.0.ciu()?)?;
        let cci = Cci550::init(self.0.cci()?, [0, 1, 2, 3, 4, 5, 6])?;
        let entry = self.0.reset_entry().as_u64();
        for offset in RESET_VECTOR {
            ciu.write(offset, entry as u32)?;
            ciu.write(offset + 4, (entry >> 32) as u32)?;
        }
        cci.enable_coherency()?;
        wake.keep_powered(HartId::current().raw())?;
        wakeup::init(Box::new(wake))?;
        Ok(None)
    }
}

struct HartWakeup(MmioRegion);

impl HartWakeup {
    fn keep_powered(&self, id: usize) -> Result<()> {
        let cluster = *CLUSTER_IDLE.get(id).ok_or(Error::InvalidParam)?;
        for (offset, mask) in [
            (cluster, CLUSTER_POWER_DOWN),
            (CORE_IDLE[id], CORE_POWER_DOWN),
        ] {
            let value = self.0.read::<u32>(offset)?;
            self.0.write(offset, value & !mask)?;
        }
        Ok(())
    }
}

impl ResetWakeupDevice for HartWakeup {
    fn wake_from_reset(&self, hart: HartId) -> Result<bool> {
        // Stopped harts stay in Runtime's park loop and resume by IPI.
        if hart.is_booted() {
            return Ok(false);
        }
        let id = hart.raw();
        self.keep_powered(id)?;
        io_barrier();
        // K3 selects the register by target hart, including on the A100 clusters.
        self.0
            .write(WAKEUP_BASE[id / 4] + (id % 4) * 4, 1u32 << id)?;
        Ok(true)
    }
}
