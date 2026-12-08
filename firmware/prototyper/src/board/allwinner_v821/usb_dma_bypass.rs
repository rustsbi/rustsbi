//! V821 USB DMA word-address bypass register.

use runtime::{
    Result,
    boot::DeviceTreeView,
    memory::{MmioRegion, RegRange, io_barrier},
};

use crate::devicetree::{find_unique, is_compatible};

const COMPATIBLE: &str = "allwinner,sunxi-udc";
const DMA_BYPASS_OFFSET: usize = 0x5c0;
const DMA_BYPASS_SIZE: usize = 4;
const DMA_BYPASS_ENABLE: u32 = 1;

/// Parses the single enabled USB controller node and its bypass register.
pub(super) fn describe(fdt: &DeviceTreeView<'_>) -> Result<Option<RegRange>> {
    find_unique(fdt, |node, _| {
        if !is_compatible(node, &[COMPATIBLE]) {
            return Ok(None);
        }
        fdt.reg(node)?
            .subrange(DMA_BYPASS_OFFSET, DMA_BYPASS_SIZE)
            .map(Some)
    })
}

pub(crate) struct UsbDmaBypass {
    registers: MmioRegion,
}

impl UsbDmaBypass {
    pub(super) fn init(registers: RegRange) -> Result<Self> {
        Ok(Self {
            registers: MmioRegion::acquire(registers)?,
        })
    }

    pub(crate) fn enable(&self) -> Result<()> {
        io_barrier();
        self.registers.write(0, DMA_BYPASS_ENABLE.to_le())?;
        io_barrier();
        Ok(())
    }
}
