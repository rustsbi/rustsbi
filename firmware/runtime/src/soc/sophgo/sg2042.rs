//! SG2042 SoC capability recognized from the Devicetree root.
//!
//! All SG2042 cores are 64-bit RISC-V T-Head C920 cores.
//!
//! # References
//!
//! - [Linux SG2042 Devicetree](https://github.com/torvalds/linux/blob/a3a8c25c59f8024eb70a460767ff0d7bcb213338/arch/riscv/boot/dts/sophgo/sg2042.dtsi):
//!   `sophgo,sg2042` root compatible.
//! - [Linux SG2042 CPU Devicetree](https://github.com/torvalds/linux/blob/a3a8c25c59f8024eb70a460767ff0d7bcb213338/arch/riscv/boot/dts/sophgo/sg2042-cpus.dtsi):
//!   64-core RV64 T-Head C920 topology.
//! - [Linux Milk-V Pioneer Devicetree](https://github.com/torvalds/linux/blob/a3a8c25c59f8024eb70a460767ff0d7bcb213338/arch/riscv/boot/dts/sophgo/sg2042-milkv-pioneer.dts):
//!   `milkv,pioneer` and `sophgo,sg2042` board compatible.
//! - [OpenSBI SG2042 platform](https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/platform/generic/sophgo/sg2042.c):
//!   platform match for `sophgo,sg2042` and T-Head C9xx workarounds.
//! - [OpenSBI T-Head C9xx PMU](https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/platform/generic/thead/thead_c9xx_pmu.c):
//!   `mcounterof`, `mcounterwen`, and `mcounterinten` counter enable/disable sequence.

use csr::{
    Clear, Set, Write,
    standard::isa::privileged::machine::HardwareCounter,
    vendor::thead::{Mcounterinten, Mcounterof, Mcounterwen},
};
use fdt::node::FdtNode;

use crate::memory::PhysAddrRange;
use crate::pmp::PmpNapotRegion;
use crate::soc::Soc;
use crate::{Error, Result};

/// A Sophgo SG2042 SoC capability recognized from the device-tree root.
///
/// The type carries no MMIO state.
#[derive(Clone, Copy)]
pub struct SophgoSg2042Soc {
    _private: (),
}

impl SophgoSg2042Soc {
    /// Physical base address of the SG2042 ACLINT MSWI register block (`16 KiB`).
    ///
    /// Defined by Linux [SG2042 CPU Devicetree](https://github.com/torvalds/linux/blob/a3a8c25c59f8024eb70a460767ff0d7bcb213338/arch/riscv/boot/dts/sophgo/sg2042-cpus.dtsi#L2268-L2270)
    /// (`clint_mswi: interrupt-controller@7094000000`).
    pub const MSWI_REGION_BASE: u64 = 0x70_9400_0000;
    /// Byte length of the SG2042 ACLINT MSWI register block.
    ///
    /// Matches the `0x4000` span on Linux `sg2042-cpus.dtsi`'s `clint_mswi` node.
    pub const MSWI_REGION_SIZE: u64 = 0x4000;
    /// Physical base address covering all 16 SG2042 cluster MTIMER windows (`1 MiB`).
    ///
    /// Pinned per Linux [SG2042 CPU Devicetree](https://github.com/torvalds/linux/blob/a3a8c25c59f8024eb70a460767ff0d7bcb213338/arch/riscv/boot/dts/sophgo/sg2042-cpus.dtsi)
    /// and [OpenSBI `sg2042.c`](https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/platform/generic/sophgo/sg2042.c#L20-L46).
    pub const MTIMER_REGION_BASE: u64 = 0x70_ac00_0000;
    /// Byte length of the coalesced SG2042 ACLINT MTIMER region.
    ///
    /// Covers all 16 `0x10000`-byte cluster windows (`16 * 0x10000 = 0x100000`)
    /// as registered in [OpenSBI `sg2042.c`](https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/platform/generic/sophgo/sg2042.c#L20-L46).
    pub const MTIMER_REGION_SIZE: u64 = 0x10_0000;

    /// Returns the M-mode-only NAPOT deny regions isolating SG2042 ACLINT MMIO.
    ///
    /// Always pins the SoC MSWI (`0x70_9400_0000`, `16 KiB`) and MTIMER
    /// (`0x70_ac00_0000`, `1 MiB`) windows even when devicetree nodes are
    /// disabled or omitted, and rejects enabled devicetree windows that fall
    /// outside those hardware bounds.
    pub fn aclint_pmp_deny_regions(
        &self,
        mswi_window: Option<PhysAddrRange>,
        mtimer_windows: &[PhysAddrRange],
    ) -> Result<[PmpNapotRegion; 2]> {
        let mswi = match mswi_window {
            Some(window) => PmpNapotRegion::coalesce_containing(
                Self::MSWI_REGION_BASE,
                Self::MSWI_REGION_SIZE,
                &[window],
            ),
            None => PmpNapotRegion::new(Self::MSWI_REGION_BASE, Self::MSWI_REGION_SIZE),
        }
        .ok_or(Error::InvalidArgs)?;

        let mtimer = if mtimer_windows.is_empty() {
            PmpNapotRegion::new(Self::MTIMER_REGION_BASE, Self::MTIMER_REGION_SIZE)
        } else {
            PmpNapotRegion::coalesce_containing(
                Self::MTIMER_REGION_BASE,
                Self::MTIMER_REGION_SIZE,
                mtimer_windows,
            )
        }
        .ok_or(Error::InvalidArgs)?;

        Ok([mswi, mtimer])
    }

    /// Clears all T-Head C9xx PMU counter interrupt-enable and overflow bits on this hart.
    pub fn reset_pmu_overflow_state(&self) {
        // SAFETY: `SophgoSg2042Soc` identifies a T-Head C920 implementing
        // `mcounterinten` and `mcounterof`, and only this hart's CSRs are cleared.
        unsafe {
            Mcounterinten::write(0usize);
            Mcounterof::write(0usize);
        }
    }

    /// Clears stale overflow state and enables write/interrupt delivery for `counter` on this hart.
    pub fn enable_pmu_counter_overflow(&self, counter: HardwareCounter) {
        // SAFETY: `SophgoSg2042Soc` identifies a T-Head C920 implementing
        // `mcounterof`, `mcounterwen`, and `mcounterinten`, and `counter` belongs to this hart.
        unsafe {
            Mcounterof::write(Clear(counter));
            Mcounterwen::write(Set(counter));
            Mcounterinten::write(Set(counter));
        }
    }

    /// Disables overflow interrupt delivery for `counter` on this hart.
    pub fn disable_pmu_counter_overflow(&self, counter: HardwareCounter) {
        // SAFETY: `SophgoSg2042Soc` identifies a T-Head C920 implementing
        // `mcounterinten`, and `counter` belongs to this hart.
        unsafe {
            Mcounterinten::write(Clear(counter));
        }
    }
}

impl Soc for SophgoSg2042Soc {
    fn from_root(root: FdtNode<'_, '_>) -> Result<Option<Self>> {
        Ok((cfg!(target_arch = "riscv64") && matches_root(root)).then_some(Self { _private: () }))
    }
}

fn matches_root(root: FdtNode<'_, '_>) -> bool {
    crate::node_is_enabled(root)
        && root
            .compatible()
            .is_some_and(|values| values.all().any(|compatible| compatible == "sophgo,sg2042"))
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::*;
    use crate::memory::PhysAddr;

    fn range(base: usize, len: usize) -> PhysAddrRange {
        PhysAddrRange::from_start_len(PhysAddr::new(base), len).unwrap()
    }

    #[test]
    fn aclint_pmp_deny_regions_pin_and_validate_windows() {
        let soc = SophgoSg2042Soc { _private: () };
        let expected = [
            PmpNapotRegion::new(SophgoSg2042Soc::MSWI_REGION_BASE, 0x4000).unwrap(),
            PmpNapotRegion::new(SophgoSg2042Soc::MTIMER_REGION_BASE, 0x10_0000).unwrap(),
        ];

        let mswi = range(0x70_9400_0000, 0x4000);
        let mtimer = [range(0x70_ac00_4000, 0xc000), range(0x70_ac0f_4000, 0xc000)];
        assert_eq!(
            soc.aclint_pmp_deny_regions(Some(mswi), &mtimer),
            Ok(expected)
        );
        assert_eq!(soc.aclint_pmp_deny_regions(None, &mtimer), Ok(expected));
        assert_eq!(soc.aclint_pmp_deny_regions(None, &[]), Ok(expected));

        assert_eq!(
            soc.aclint_pmp_deny_regions(Some(range(0x70_9400_4000, 0x4000)), &mtimer[..1]),
            Err(Error::InvalidArgs)
        );
        assert_eq!(
            soc.aclint_pmp_deny_regions(Some(mswi), &[range(0x70_ac10_0000, 0x4000)]),
            Err(Error::InvalidArgs)
        );
    }
}
