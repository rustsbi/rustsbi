//! Allwinner V821 board setup and on-chip devices.
//!
//! # References
//!
//! - Vendor platform source: [V821 SPL board setup](https://github.com/sam-yangjj/tina-v821-v1.3-brandy/blob/34809037526678ccda1720cb4b4ec7ee32272c38/brandy-2.0/spl/board/sun300iw1p1/board.c)
//!   — boot0 ISP SRAM release register.

mod a27l2;
mod usb_dma_bypass;

use runtime::{
    Error, Result,
    boot::{ColdbootHandoff, DeviceTreeView},
    memory::{MmioRegion, io_barrier},
    soc::{allwinner::AllwinnerV821Soc, andes::AndesCctl},
};

pub(crate) use a27l2::A27L2Cache;
pub(crate) use usb_dma_bypass::UsbDmaBypass;

use super::{Board, BootStage, VendorDevices};

const BOOT0_ISP_SRAM_RELEASED: u32 = 1 << 0;

/// Initialized V821 on-chip devices exposed to vendor SBI extensions.
pub(crate) struct Devices {
    pub(crate) cctl: AndesCctl,
    pub(crate) cache: A27L2Cache,
    pub(crate) usb_dma_bypass: Option<UsbDmaBypass>,
}

/// Allwinner V821 board hooks backed by Runtime's V821 SoC capability.
pub(super) struct AllwinnerV821(AllwinnerV821Soc);

impl AllwinnerV821 {
    pub(super) const fn new(soc: AllwinnerV821Soc) -> Self {
        Self(soc)
    }
}

fn release_boot0_isp_sram(soc: AllwinnerV821Soc) -> Result<()> {
    // Let the RTOS ISP driver reclaim boot0's SRAM after firmware moves to DRAM.
    let register = MmioRegion::acquire(soc.boot0_isp_sram_release())?;
    io_barrier();
    let flags = u32::from_le(register.read::<u32>(0)?);
    register.write(0, (flags | BOOT0_ISP_SRAM_RELEASED).to_le())?;
    io_barrier();
    Ok(())
}

impl Board for AllwinnerV821 {
    /// Sets up the non-cacheable PMA mirror and releases boot0's ISP SRAM.
    fn early_init(&self, stage: BootStage) -> Result<()> {
        if stage != BootStage::Cold {
            return Ok(());
        }
        self.0.init_noncacheable_alias()?;
        release_boot0_isp_sram(self.0)?;
        Ok(())
    }

    fn init(
        &self,
        fdt: &DeviceTreeView<'_>,
        handoff: &mut ColdbootHandoff,
    ) -> Result<Option<VendorDevices>> {
        handoff.protect_firmware_alias(self.0.noncacheable_alias_offset());
        let cctl = self.0.andes_cctl()?;
        let cache_regs = a27l2::describe(fdt)?.ok_or(Error::InvalidParam)?;
        let usb_regs = usb_dma_bypass::describe(fdt)?;
        let cache = A27L2Cache::init(cctl, cache_regs)?;
        let usb_dma_bypass = usb_regs.map(UsbDmaBypass::init).transpose()?;
        Ok(Some(VendorDevices::AllwinnerV821(Devices {
            cctl,
            cache,
            usb_dma_bypass,
        })))
    }
}
