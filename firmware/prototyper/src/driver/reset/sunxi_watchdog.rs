//! Allwinner Sunxi V104 and V105 watchdog reset drivers.
//!
//! # References
//!
//! - V104 reference: [F101 OpenSBI platform](https://github.com/YuzukiHD/opensbi/blob/08cbbe0bf6d2aaf0e8dbef8c548f4befdf3b7a7e/platform/generic/allwinner/sun252i-f101.c)
//!   — CFG/MODE sequence, update key, and required one-millisecond delay.
//! - V105 reference: [Tina V821 watchdog driver](https://github.com/sam-yangjj/tina-v821-v1.3-bsp/blob/4f82c3bed72342d306e1b14755f9618a6ca7a504/drivers/watchdog/sunxi_wdt.c)
//!   — V105 register offsets, update key, and stop-then-trigger ordering.

use core::{
    mem::{align_of, size_of},
    time::Duration,
};
use runtime::{
    Error, Result,
    boot::DeviceTreeView,
    irq,
    memory::{MmioRegion, io_barrier},
};

use super::{ResetDevice, ResetReason, ResetRequest, ResetType, Timebase};
use crate::devicetree::{find_unique, is_compatible};

const UPDATE_KEY: u32 = 0x16aa << 16;

fn is_supported_watchdog_request(request: ResetRequest) -> bool {
    matches!(
        (request.reset_type, request.reset_reason),
        (
            ResetType::ColdReboot | ResetType::WarmReboot,
            ResetReason::NoReason | ResetReason::SystemFailure,
        )
    )
}

const V104_COMPATIBLES: [&str; 2] = ["allwinner,sun20i-d1-wdt", "allwinner,wdt-v104"];
const V104_CONFIG_OFFSET: usize = 0x14;
const V104_MODE_OFFSET: usize = 0x18;
const V104_REGISTER_SPAN: usize = V104_MODE_OFFSET + size_of::<u32>();
const V104_CONFIG_ENABLE: u32 = 1 << 0;
const V104_MODE_ENABLE: u32 = 1 << 0;
const V104_RESET_DISABLE_DELAY: Duration = Duration::from_millis(1);

/// Discovers and initializes a V104 watchdog, if present.
pub(super) fn init_v104(fdt: &DeviceTreeView<'_>) -> Result<Option<V104Watchdog>> {
    let Some(registers) = find_unique(fdt, |node, _| {
        if !is_compatible(node, &V104_COMPATIBLES) {
            return Ok(None);
        }
        fdt.reg(node).map(Some)
    })?
    else {
        return Ok(None);
    };
    let timebase = Timebase::current()?;
    let registers = registers.subrange(0, V104_REGISTER_SPAN)?;
    if !registers.start().is_aligned_to(align_of::<u32>()) {
        return Err(Error::InvalidParam);
    }
    Ok(Some(V104Watchdog {
        registers: MmioRegion::acquire(registers)?,
        timebase,
    }))
}

/// A V104 watchdog bound to its MMIO window and platform timebase.
pub(super) struct V104Watchdog {
    registers: MmioRegion,
    timebase: Timebase,
}

impl V104Watchdog {
    fn read(&self, offset: usize) -> Result<u32> {
        self.registers.read::<u32>(offset).map(u32::from_le)
    }

    fn write(&mut self, offset: usize, value: u32) -> Result<()> {
        self.registers.write(offset, value.to_le())?;
        io_barrier();
        Ok(())
    }

    fn start_reset(&mut self) -> Result<()> {
        io_barrier();
        self.write(V104_MODE_OFFSET, UPDATE_KEY)?;
        let config = self.read(V104_CONFIG_OFFSET)?;
        self.write(
            V104_CONFIG_OFFSET,
            (config & !V104_CONFIG_ENABLE) | UPDATE_KEY,
        )?;
        self.timebase.delay(V104_RESET_DISABLE_DELAY)?;

        self.write(V104_CONFIG_OFFSET, UPDATE_KEY | V104_CONFIG_ENABLE)?;
        let mode = self.read(V104_MODE_OFFSET)?;
        self.write(V104_MODE_OFFSET, mode | V104_MODE_ENABLE | UPDATE_KEY)
    }
}

impl ResetDevice for V104Watchdog {
    fn system_reset(&mut self, request: ResetRequest) -> Result<!> {
        if !is_supported_watchdog_request(request) {
            return Err(Error::InvalidParam);
        }
        self.start_reset().map_err(|_| Error::Io)?;
        irq::disable_local_and_halt()
    }
}

const V105_COMPATIBLE: &str = "allwinner,wdt-v105";
const V105_SOFTWARE_RESET_OFFSET: usize = 0x08;
const V105_MODE_OFFSET: usize = 0x18;
const V105_REGISTER_SPAN: usize = V105_MODE_OFFSET + size_of::<u32>();
const V105_RESET_GATE_ENABLE: u32 = 1 << 3;
const V105_RESET_GATE_OFFSET: usize = 0x1c;
const V105_MODE_WRITABLE_BITS: u32 = 0x0000_fffe;
const V105_SOFTWARE_RESET_TRIGGER: u32 = 1;

/// Discovers and initializes the V105 watchdog and its optional RTC reset gate.
pub(super) fn init_v105(fdt: &DeviceTreeView<'_>) -> Result<Option<V105Watchdog>> {
    let Some(registers) = find_unique(fdt, |node, _| {
        if is_compatible(node, &[V105_COMPATIBLE]) {
            return fdt.reg(node).map(Some);
        }
        Ok(None)
    })?
    else {
        return Ok(None);
    };
    let reset_gate = find_unique(fdt, |node, _| {
        runtime::soc::allwinner::rtc_v203_gprcm(fdt, node)
    })?;
    let registers = registers.subrange(0, V105_REGISTER_SPAN)?;
    if !registers.start().is_aligned_to(align_of::<u32>()) {
        return Err(Error::InvalidParam);
    }
    let registers = MmioRegion::acquire(registers)?;
    let reset_gate = reset_gate
        .map(|registers| {
            let gate = registers.subrange(V105_RESET_GATE_OFFSET, size_of::<u32>())?;
            if !gate.start().is_aligned_to(align_of::<u32>()) {
                return Err(Error::InvalidParam);
            }
            MmioRegion::acquire(gate)
        })
        .transpose()?;
    Ok(Some(V105Watchdog {
        registers,
        reset_gate,
    }))
}

/// A V105 watchdog bound to its MMIO window and optional RTC reset gate.
pub(super) struct V105Watchdog {
    registers: MmioRegion,
    reset_gate: Option<MmioRegion>,
}

impl V105Watchdog {
    fn read(&self, offset: usize) -> Result<u32> {
        self.registers.read::<u32>(offset).map(u32::from_le)
    }

    fn write(&mut self, offset: usize, value: u32) -> Result<()> {
        self.registers.write(offset, value.to_le())?;
        io_barrier();
        Ok(())
    }

    fn start_reset(&mut self) -> Result<()> {
        io_barrier();
        if let Some(gate) = &self.reset_gate {
            let value = u32::from_le(gate.read::<u32>(0)?) | V105_RESET_GATE_ENABLE;
            gate.write(0, value.to_le())?;
            io_barrier();
        }

        let mode = self.read(V105_MODE_OFFSET)?;
        let stopped = (mode & V105_MODE_WRITABLE_BITS) | UPDATE_KEY;
        self.write(V105_MODE_OFFSET, stopped)?;
        self.write(
            V105_SOFTWARE_RESET_OFFSET,
            UPDATE_KEY | V105_SOFTWARE_RESET_TRIGGER,
        )
    }
}

impl ResetDevice for V105Watchdog {
    fn system_reset(&mut self, request: ResetRequest) -> Result<!> {
        if !is_supported_watchdog_request(request) {
            return Err(Error::InvalidParam);
        }
        self.start_reset().map_err(|_| Error::Io)?;
        irq::disable_local_and_halt()
    }
}
