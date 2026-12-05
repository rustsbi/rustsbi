//! Allwinner V104 watchdog reset driver.
//!
//! Reset requires a running watchdog clock and a working firmware time source.
//! The reset mutex only serializes calls through this driver, so firmware and
//! the supervisor must avoid programming the watchdog through another driver.
//!
//! # References
//!
//! - Reference implementation: [F101 OpenSBI platform](https://github.com/YuzukiHD/opensbi/blob/08cbbe0bf6d2aaf0e8dbef8c548f4befdf3b7a7e/platform/generic/allwinner/sun252i-f101.c)
//!   — CFG/MODE sequence, update key, and required one-millisecond delay.

mod description;
mod device;

use runtime::{FdtNode, PlatformView};

use super::super::primary_registers;
pub(in super::super) use description::Desc;
pub(in super::super) use device::V104Watchdog;

const COMPATIBLES: [&str; 2] = ["allwinner,sun20i-d1-wdt", "allwinner,wdt-v104"];

/// Parses the watchdog registers without acquiring their MMIO region.
pub(in super::super) fn describe(
    platform: &PlatformView<'_>,
    node: FdtNode<'_, '_>,
    timebase_frequency_hz: Option<u32>,
) -> runtime::Result<Option<Desc>> {
    let Some(compatibles) = node.compatible() else {
        return Ok(None);
    };
    if !compatibles
        .all()
        .any(|compatible| COMPATIBLES.contains(&compatible))
    {
        return Ok(None);
    }
    let registers = primary_registers(platform, node)?;
    Ok(Some(Desc {
        registers,
        timebase_frequency_hz,
    }))
}
