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

use fdt::node::FdtNode;

use crate::Result;
use crate::soc::Soc;

/// A Sophgo SG2042 SoC capability recognized from the device-tree root.
///
/// The type carries no MMIO state.
#[derive(Clone, Copy)]
pub struct SophgoSg2042Soc {
    _private: (),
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

