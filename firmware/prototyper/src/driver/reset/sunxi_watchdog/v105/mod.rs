//! Allwinner V105 watchdog reset driver.
//!
//! Reset requests can enable a gate in the RTC V203 `gprcm_reg` window.
//! Discovery and initialization leave the watchdog and reset gate untouched.
//!
//! # References
//!
//! - Vendor implementation: [Tina V821 watchdog driver](https://github.com/sam-yangjj/tina-v821-v1.3-bsp/blob/4f82c3bed72342d306e1b14755f9618a6ca7a504/drivers/watchdog/sunxi_wdt.c)
//!   — V105 register offsets, update key, and stop-then-trigger ordering.

mod description;
mod device;

use runtime::{Result, boot::DeviceTreeView};

use crate::devicetree::{find_unique, is_compatible};

pub(in super::super) use description::Desc;
pub(in super::super) use device::V105Watchdog;

const COMPATIBLE: &str = "allwinner,wdt-v105";

/// Discovers the watchdog and its optional RTC reset gate.
pub(in super::super) fn describe(fdt: &DeviceTreeView<'_>) -> Result<Option<Desc>> {
    let registers = find_unique(fdt, |node, _| {
        if is_compatible(node, &[COMPATIBLE]) {
            return fdt.reg(node).map(Some);
        }
        Ok(None)
    })?;
    let Some(registers) = registers else {
        return Ok(None);
    };
    let reset_gate = find_unique(fdt, |node, _| {
        runtime::soc::allwinner::rtc_v203_gprcm(fdt, node)
    })?;
    Ok(Some(Desc {
        registers,
        reset_gate,
    }))
}
