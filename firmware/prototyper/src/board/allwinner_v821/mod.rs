//! Allwinner V821 board setup and on-chip devices.
//!
//! # References
//!
//! - Vendor platform source: [V821 SPL board setup](https://github.com/sam-yangjj/tina-v821-v1.3-brandy/blob/34809037526678ccda1720cb4b4ec7ee32272c38/brandy-2.0/spl/board/sun300iw1p1/board.c)
//!   — A27L2 machine-timer clock gate and boot0 ISP SRAM release register.

mod a27l2;
mod usb_dma_bypass;

use alloc::vec::Vec;
use runtime::{
    Error, Result,
    boot::DeviceTreeView,
    hart::HartId,
    memory::{MmioRegion, PhysAddrRange, io_barrier},
    soc::allwinner::AllwinnerV821Soc,
};

pub(crate) use a27l2::A27L2Cache;
pub(crate) use usb_dma_bypass::UsbDmaBypass;

use super::Board;
use crate::sbi::vendor::Vendor;

const PLMT_CLOCK_ENABLE: u32 = 1 << 31;
const BOOT0_ISP_SRAM_RELEASED: u32 = 1 << 0;

struct BootControl {
    isp_sram_release: MmioRegion,
    plmt_clock: Option<MmioRegion>,
}

impl BootControl {
    fn acquire(soc: AllwinnerV821Soc, uses_plmt_timer: bool) -> Result<Self> {
        let plmt_clock = uses_plmt_timer
            .then(|| MmioRegion::acquire(soc.plmt_clock_control()))
            .transpose()?;
        let isp_sram_release = MmioRegion::acquire(soc.boot0_isp_sram_release())?;
        Ok(Self {
            isp_sram_release,
            plmt_clock,
        })
    }

    fn release_isp_sram(&self) -> Result<()> {
        // Let the RTOS ISP driver reclaim boot0's SRAM after firmware moves to DRAM.
        io_barrier();
        let flags = u32::from_le(self.isp_sram_release.read::<u32>(0)?);
        self.isp_sram_release
            .write(0, (flags | BOOT0_ISP_SRAM_RELEASED).to_le())?;
        io_barrier();
        Ok(())
    }

    fn enable_plmt_clock(&self) -> Result<()> {
        if let Some(clock) = &self.plmt_clock {
            let value = u32::from_le(clock.read::<u32>(0)?);
            clock.write(0, (value | PLMT_CLOCK_ENABLE).to_le())?;
            io_barrier();
        }
        Ok(())
    }
}

/// Allwinner V821 board hooks backed by Runtime's V821 SoC capability.
pub(super) struct AllwinnerV821(AllwinnerV821Soc);

impl AllwinnerV821 {
    pub(super) const fn new(soc: AllwinnerV821Soc) -> Self {
        Self(soc)
    }
}

impl Board for AllwinnerV821 {
    /// Validates single-hart topology, sets up the non-cacheable PMA mirror,
    /// releases boot0's ISP SRAM, and enables the PLMT clock when active.
    fn early_init(&self, uses_plmt_timer: bool) -> Result<Option<u64>> {
        let hart = HartId::current();
        if hart.raw() != 0 || HartId::count() != 1 {
            return Err(Error::NotSupported);
        }
        let alias = self.0.init_noncacheable_alias()?;
        let control = BootControl::acquire(self.0, uses_plmt_timer)?;
        control.release_isp_sram()?;
        control.enable_plmt_clock()?;
        Ok(Some(alias))
    }

    fn init(
        &self,
        fdt: &DeviceTreeView<'_>,
        _pmp_deny: &mut Vec<PhysAddrRange>,
    ) -> Result<Option<Vendor>> {
        let cctl = self.0.andes_cctl()?;
        let cache_regs = a27l2::describe(fdt)?.ok_or(Error::InvalidParam)?;
        let usb_regs = usb_dma_bypass::describe(fdt)?;
        let cache = A27L2Cache::init(cctl, cache_regs)?;
        let usb_dma_bypass = usb_regs.map(UsbDmaBypass::init).transpose()?;
        Ok(Some(Vendor::new(cctl, cache, usb_dma_bypass)))
    }
}
