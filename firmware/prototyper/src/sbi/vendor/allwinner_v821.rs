//! Allwinner V821 vendor SBI extensions.
//!
//! The extensions provide cache maintenance and optional USB DMA bypass.
//!
//! # References
//!
//! - Vendor ABI: [V821 U-Boot SBI definitions](https://github.com/sam-yangjj/tina-v821-v1.3-brandy/blob/34809037526678ccda1720cb4b4ec7ee32272c38/brandy-2.0/u-boot-2018/arch/riscv/include/asm/sbi.h)
//!   — Andes extension ID and function IDs.
//! - Vendor caller: [V821 U-Boot A27L2 cache support](https://github.com/sam-yangjj/tina-v821-v1.3-brandy/blob/34809037526678ccda1720cb4b4ec7ee32272c38/brandy-2.0/u-boot-2018/arch/riscv/cpu/A27L2/cache.c)
//!   — physical start/length range arguments used by the cache calls.

use runtime::{
    Error, Result,
    memory::PhysAddr,
    rustsbi::{self, Extension as SbiExtension, SbiRet, VendorSBI},
    soc::andes::AndesCctl,
};

use crate::board::allwinner_v821::{A27L2Cache, Devices, UsbDmaBypass};

/// EID of the V821 BSP's Andes cache-maintenance extension.
const ANDES_EXTENSION: usize = 0x0900_031e;
/// EID of the V821 BSP's AWBASE extension.
const AWBASE_EXTENSION: usize = 0x5445_5335;

const FID_GET_MCACHE_CTL: usize = 0;
const FID_GET_MMISC_CTL: usize = 1;
const FID_FLUSH_ALL: usize = 23;
const FID_WRITE_BACK_RANGE: usize = 27;
const FID_INVALIDATE_RANGE: usize = 28;
const FID_USB_DMA_BYPASS: usize = 11;

/// Vendor-specific extensions implemented by the V821 platform.
#[derive(VendorSBI)]
#[rustsbi(crate = rustsbi)]
pub(super) struct Extensions {
    #[rustsbi(extension(eid = ANDES_EXTENSION))]
    andes: Andes,
    #[rustsbi(extension(eid = AWBASE_EXTENSION))]
    awbase: Option<Awbase>,
}

impl Extensions {
    /// Assembles the V821 vendor extensions from initialized board devices.
    pub(super) fn new(devices: Devices) -> Self {
        Self {
            andes: Andes {
                cctl: devices.cctl,
                cache: devices.cache,
            },
            awbase: devices.usb_dma_bypass.map(|device| Awbase { device }),
        }
    }
}

struct Andes {
    cctl: AndesCctl,
    cache: A27L2Cache,
}

impl SbiExtension for Andes {
    #[inline]
    fn probe(&self) -> usize {
        1
    }

    fn handle(&self, fid: usize, args: [usize; 6]) -> SbiRet {
        match fid {
            FID_GET_MCACHE_CTL => SbiRet::success(self.cctl.read_mcache_ctl()),
            FID_GET_MMISC_CTL => SbiRet::success(self.cctl.read_mmisc_ctl()),
            FID_FLUSH_ALL => map_vendor_result(self.cache.flush_all()),
            FID_WRITE_BACK_RANGE => {
                map_vendor_result(self.cache.write_back_range(PhysAddr::new(args[0]), args[1]))
            }
            FID_INVALIDATE_RANGE => {
                map_vendor_result(self.cache.invalidate_range(PhysAddr::new(args[0]), args[1]))
            }
            _ => SbiRet::not_supported(),
        }
    }
}

struct Awbase {
    device: UsbDmaBypass,
}

impl SbiExtension for Awbase {
    #[inline]
    fn probe(&self) -> usize {
        1
    }

    fn handle(&self, fid: usize, _: [usize; 6]) -> SbiRet {
        match fid {
            FID_USB_DMA_BYPASS => map_vendor_result(self.device.enable()),
            _ => SbiRet::not_supported(),
        }
    }
}

fn map_vendor_result(result: Result<()>) -> SbiRet {
    match result {
        Ok(()) => SbiRet::success(0),
        Err(Error::InvalidParam | Error::InvalidAddress) => SbiRet::invalid_param(),
        Err(_) => SbiRet::failed(),
    }
}
