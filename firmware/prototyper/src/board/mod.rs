//! Board abstraction, selection, and publication across coldboot and warmboot.

pub(crate) mod allwinner_v821;
mod allwinner_v861;
mod sophgo_sg2042;
mod spacemit_k1;

use alloc::{boxed::Box, vec::Vec};
use runtime::{
    Error, Result,
    boot::DeviceTreeView,
    memory::PhysAddrRange,
    soc::{
        Soc,
        allwinner::{AllwinnerV821Soc, AllwinnerV861Soc},
        sophgo::SophgoSg2042Soc,
        spacemit::SpacemitK1Soc,
    },
    sync::Once,
};

use crate::sbi::vendor::Vendor;

/// Board-specific startup operations performed across coldboot and warmboot.
pub(crate) trait Board: Send + Sync {
    /// Hardware setup required before console and core timer/IPI MMIO access.
    fn early_init(&self, _uses_plmt_timer: bool) -> Result<Option<u64>> {
        Ok(None)
    }

    /// Initializes board-specific wakeup, isolation, or vendor SBI hardware
    /// after core devices are ready.
    fn init(
        &self,
        _fdt: &DeviceTreeView<'_>,
        _pmp_deny: &mut Vec<PhysAddrRange>,
    ) -> Result<Option<Vendor>> {
        Ok(None)
    }

    /// Runs board-specific setup on secondary or hardware-reset warmboot harts.
    fn warm_init(&self) -> Result<()> {
        Ok(())
    }
}

/// Default board with no platform-specific startup overrides.
pub(crate) struct Generic;

impl Board for Generic {}

static BOARD: Once<Box<dyn Board>> = Once::new();

/// Selects the concrete board from Runtime's recognized SoC capabilities.
pub(crate) fn select(fdt: &DeviceTreeView<'_>) -> Result<Box<dyn Board>> {
    if let Some(soc) = AllwinnerV821Soc::detect(fdt)? {
        return Ok(Box::new(allwinner_v821::AllwinnerV821::new(soc)));
    }
    if let Some(soc) = AllwinnerV861Soc::detect(fdt)? {
        return Ok(Box::new(allwinner_v861::AllwinnerV861::new(soc)));
    }
    if let Some(soc) = SpacemitK1Soc::detect(fdt)? {
        return Ok(Box::new(spacemit_k1::SpacemitK1::new(soc)));
    }
    if let Some(soc) = SophgoSg2042Soc::detect(fdt)? {
        return Ok(Box::new(sophgo_sg2042::SophgoSg2042::new(soc)));
    }
    Ok(Box::new(Generic))
}

/// Publishes the selected board once at the end of coldboot for warmboot harts.
pub(crate) fn publish(board: Box<dyn Board>) -> Result<()> {
    let mut published = false;
    BOARD.call_once(|| {
        published = true;
        board
    });
    published.then_some(()).ok_or(Error::AlreadyAvailable)
}

/// Returns the published board for warmboot initialization.
pub(crate) fn current() -> Result<&'static dyn Board> {
    BOARD.get().map(Box::as_ref).ok_or(Error::InvalidState)
}
