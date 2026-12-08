//! SpacemiT K1 capability, fixed APMU/CIU/CCI register windows, hart cache/L2
//! setup, and reset-entry bridge.

use csr::{
    standard::isa::privileged::machine::Mhartid,
    vendor::spacemit::k1::{Ml2setup, Msetup},
};

use super::super::{Soc, matches_root};
use crate::{
    Result,
    boot::DeviceTreeView,
    irq,
    memory::{PhysAddr, RegRange},
};

const APMU_BASE: PhysAddr = PhysAddr::new(0xd428_2800);
const APMU_SIZE: usize = 0x400;
const CIU_BASE: PhysAddr = PhysAddr::new(0xd428_2c00);
const CIU_SIZE: usize = 0x2d0;
const CCI_BASE: PhysAddr = PhysAddr::new(0xd850_0000);
const CCI_SIZE: usize = 0x3000;

/// Capability recognized for a SpacemiT K1 (`spacemit,k1x`) SoC.
#[derive(Clone, Copy)]
pub struct SpacemitK1Soc {
    _private: (),
}

impl Soc for SpacemitK1Soc {
    fn detect(fdt: &DeviceTreeView<'_>) -> Result<Option<Self>> {
        Ok(matches_root(fdt, &["spacemit,k1x"]).then_some(Self { _private: () }))
    }
}

impl SpacemitK1Soc {
    /// Returns the validated APMU register window.
    pub fn apmu(self) -> RegRange {
        RegRange::from_start_len(APMU_BASE, APMU_SIZE).expect("K1 APMU window is valid")
    }

    /// Returns the validated CIU register window.
    pub fn ciu(self) -> RegRange {
        RegRange::from_start_len(CIU_BASE, CIU_SIZE).expect("K1 CIU window is valid")
    }

    /// Returns the validated CCI-550 register window.
    pub fn cci(self) -> RegRange {
        RegRange::from_start_len(CCI_BASE, CCI_SIZE).expect("K1 CCI window is valid")
    }

    /// Returns Runtime's K1 hardware reset entry address.
    pub fn reset_entry(self) -> PhysAddr {
        PhysAddr::new(reset_entry_asm as *const () as usize)
    }

    /// Initializes the current K1 hart's L2/cache CSRs during coldboot or loader warmboot.
    pub fn init_hart(self) {
        let _irq = irq::disable_local();
        // SAFETY: Caller confirmed K1 hardware and owns this hart's L2/cache CSRs.
        unsafe { prepare_k1_hart() };
    }
}

#[unsafe(naked)]
unsafe extern "C" fn prepare_k1_hart() {
    core::arch::naked_asm!(
        "csrr t0, {hart_id}",
        "andi t0, t0, {cluster_mask}",
        "li t1, {hart_enable}",
        "sll t1, t1, t0",
        "csrs {l2}, t1",
        "li t0, {features}",
        "csrs {setup}, t0",
        "ret",
        hart_id = const Mhartid::NUMBER,
        cluster_mask = const Ml2setup::CLUSTER_HART_MASK,
        hart_enable = const Ml2setup::FIRST_HART_ENABLE,
        l2 = const Ml2setup::NUMBER,
        setup = const Msetup::NUMBER,
        features = const {
            Msetup::DE.mask()
                | Msetup::IE.mask()
                | Msetup::BPE.mask()
                | Msetup::PFE.mask()
                | Msetup::MME.mask()
                | Msetup::ECCE.mask()
        },
    );
}

#[unsafe(naked)]
unsafe extern "C" fn reset_entry_asm() -> ! {
    core::arch::naked_asm!(
        ".balign 4",
        ".option push",
        ".option norelax",
        "lla a0, {prepare}",
        "li a1, 0",
        ".option pop",
        "tail {entry}",
        prepare = sym prepare_k1_hart,
        entry = sym crate::boot::reset_hart_entry,
    );
}
