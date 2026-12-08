//! Allwinner SoC capabilities and custom-CSR mechanisms.
//!
//! Each submodule exposes one root-compatible capability plus the fixed
//! resources and machine-mode mechanisms authorized by that capability.

pub mod v821;
pub mod v861;

use fdt::node::FdtNode;

use crate::{
    Error, Result,
    boot::DeviceTreeView,
    memory::{PhysAddr, RegRange},
};

/// Returns the GPRCM register window of an enabled `allwinner,rtc-v203` node.
///
/// The vendor `gprcm_reg` property stores a big-endian 64-bit address followed
/// by a big-endian 64-bit length, independent of parent cell counts.
pub fn rtc_v203_gprcm<'tree>(
    fdt: &DeviceTreeView<'tree>,
    node: FdtNode<'_, 'tree>,
) -> Result<Option<RegRange>> {
    if !DeviceTreeView::node_is_enabled(node)
        || !node
            .compatible()
            .is_some_and(|values| values.all().any(|value| value == "allwinner,rtc-v203"))
    {
        return Ok(None);
    }
    let Some(bytes) = fdt.property_bytes(node, "gprcm_reg")? else {
        return Ok(None);
    };
    let ([start_bytes, len_bytes], []) = bytes.as_chunks::<8>() else {
        return Err(Error::InvalidArgs);
    };
    let start = usize::try_from(u64::from_be_bytes(*start_bytes)).map_err(|_| Error::InvalidArgs)?;
    let len = usize::try_from(u64::from_be_bytes(*len_bytes)).map_err(|_| Error::InvalidArgs)?;
    RegRange::from_start_len(PhysAddr::new(start), len).map(Some)
}
