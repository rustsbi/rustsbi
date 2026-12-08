//! Per-chip SoC capabilities recognized from the validated boot FDT.

pub mod allwinner;
pub mod andes;
pub mod sophgo;
pub mod spacemit;

use crate::{Result, boot::DeviceTreeView};

/// A chip-specific hardware capability recognized from the boot FDT.
pub trait Soc: Sized + Copy {
    /// Recognizes this SoC from the validated boot device tree.
    fn detect(fdt: &DeviceTreeView<'_>) -> Result<Option<Self>>;
}

pub(crate) fn matches_root(fdt: &DeviceTreeView<'_>, compatibles: &[&str]) -> bool {
    let root = fdt.root();
    DeviceTreeView::node_is_enabled(root)
        && root
            .compatible()
            .is_some_and(|names| names.all().any(|name| compatibles.contains(&name)))
}
