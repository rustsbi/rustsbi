//! Allwinner V821 (RV32 Andes A27L2) capability, fixed boot-control windows,
//! and non-cacheable physical mirror PMA setup.

use core::mem::size_of;

use super::super::{Soc, andes::AndesCctl, matches_root};
use crate::{
    Error, Result,
    boot::DeviceTreeView,
    memory::{PhysAddr, RegRange},
};

const NONCACHEABLE_ALIAS_OFFSET: u64 = 0x1_0000_0000;
const PLMT_CLOCK_CONTROL: PhysAddr = PhysAddr::new(0x4200_1000 + 0x10);
const PRCM_SYSTEM_PRIVATE0: PhysAddr = PhysAddr::new(0x4a00_0200);

/// Capability recognized for an Allwinner V821 (RV32 Andes A27L2) SoC.
#[derive(Clone, Copy)]
pub struct AllwinnerV821Soc {
    _private: (),
}

impl Soc for AllwinnerV821Soc {
    fn detect(fdt: &DeviceTreeView<'_>) -> Result<Option<Self>> {
        if !matches_root(fdt, &["allwinner,v821"]) {
            return Ok(None);
        }
        #[cfg(target_arch = "riscv32")]
        {
            Ok(Some(Self { _private: () }))
        }
        #[cfg(not(target_arch = "riscv32"))]
        {
            Err(Error::NotSupported)
        }
    }
}

impl AllwinnerV821Soc {
    /// Returns the validated register window for the A27L2 PLMT clock gate.
    pub fn plmt_clock_control(self) -> RegRange {
        RegRange::from_start_len(PLMT_CLOCK_CONTROL, size_of::<u32>())
            .expect("V821 PLMT clock-control window is valid")
    }

    /// Returns the validated register window for boot0's ISP SRAM release flag.
    pub fn boot0_isp_sram_release(self) -> RegRange {
        RegRange::from_start_len(PRCM_SYSTEM_PRIVATE0, size_of::<u32>())
            .expect("V821 PRCM private register window is valid")
    }

    /// Returns the Andes L1 CCTL cache-maintenance capability for this hart.
    pub fn andes_cctl(self) -> Result<AndesCctl> {
        #[cfg(target_arch = "riscv32")]
        {
            use csr::{
                Read, standard::isa::privileged::machine::Mvendorid, vendor::andes::VENDOR_ID,
            };

            if Mvendorid::read() != VENDOR_ID {
                return Err(Error::InvalidParam);
            }
            Ok(AndesCctl::new())
        }
        #[cfg(not(target_arch = "riscv32"))]
        {
            Err(Error::NotSupported)
        }
    }

    /// Returns the physical offset of V821's 4 GiB..8 GiB non-cacheable mirror.
    pub const fn noncacheable_alias_offset(self) -> u64 {
        NONCACHEABLE_ALIAS_OFFSET
    }

    /// Verifies single-hart RV32 Andes hardware and marks V821's 4 GiB..8 GiB
    /// physical mirror non-cacheable in Andes PMA entry 15.
    pub fn init_noncacheable_alias(self) -> Result<()> {
        #[cfg(target_arch = "riscv32")]
        {
            use crate::{hart::HartId, instruction::fence_all, irq};
            use csr::{
                Read, Write,
                standard::isa::privileged::machine::Mvendorid,
                vendor::andes::{PmaAddress, PmaEntryConfig, Pmaaddr15, Pmacfg3, VENDOR_ID},
            };

            let hart = HartId::current();
            if hart.raw() != 0 || HartId::count() != 1 || Mvendorid::read() != VENDOR_ID {
                return Err(Error::InvalidParam);
            }
            let address = PmaAddress::napot(NONCACHEABLE_ALIAS_OFFSET, NONCACHEABLE_ALIAS_OFFSET)
                .expect("V821's noncacheable alias has a representable NAPOT encoding");
            let _irq = irq::disable_local();
            // SAFETY: Coldboot verified RV32 single-hart Andes V821 with writable PMA entry 15.
            unsafe {
                let mut cfg = Pmacfg3::read_unchecked().into_write();
                cfg.set(Pmacfg3::ENTRY15, PmaEntryConfig::NONCACHEABLE_NAPOT);
                Pmaaddr15::write(address);
                Pmacfg3::write(cfg);
                fence_all();
            }
            Ok(())
        }
        #[cfg(not(target_arch = "riscv32"))]
        {
            Err(Error::NotSupported)
        }
    }
}
