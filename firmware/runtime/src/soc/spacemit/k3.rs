//! SpacemiT K3 AP reset entry for X100 and A100 harts.
//!
//! [OpenSBI K3 warm entry](https://github.com/riscv-software-src/opensbi/blob/157b2a429811111a83b1c9c38bd5a0355c38fceb/platform/generic/spacemit/k3_asm.S).

use super::super::{Soc, matches_root};
use crate::{
    Result,
    boot::DeviceTreeView,
    irq,
    memory::{LinkedImage, PhysAddr, RegRange, io_barrier},
};
use csr::{
    Read,
    standard::isa::privileged::machine::Mhartid,
    vendor::spacemit::k3::{Ml2setup, Msetup, Pmacfg0},
};

/// K3 application processor with the vendor PMA registers present.
#[derive(Clone, Copy)]
pub struct SpacemitK3Soc {
    _private: (),
}

impl Soc for SpacemitK3Soc {
    fn detect(fdt: &DeviceTreeView<'_>) -> Result<Option<Self>> {
        if usize::BITS != 64 || !matches_root(fdt, &["spacemit,k3"]) {
            return Ok(None);
        }
        let _irq = irq::disable_local();
        // SAFETY: The K3 root identifies the CSR. Startup installed trap recovery
        // before board selection. Models without the vendor CSR use generic boot.
        Ok(unsafe { Pmacfg0::try_read() }
            .ok()
            .map(|_| Self { _private: () }))
    }
}

impl SpacemitK3Soc {
    /// Application power management unit.
    pub fn apmu(self) -> Result<RegRange> {
        RegRange::from_start_len(PhysAddr::new(0xd428_2800), 0x400)
    }

    /// Cluster reset vector registers.
    pub fn ciu(self) -> Result<RegRange> {
        RegRange::from_start_len(PhysAddr::new(0xd428_2c00), 0x400)
    }

    /// CCI-550 global registers and seven slave interfaces.
    pub fn cci(self) -> Result<RegRange> {
        RegRange::from_start_len(PhysAddr::new(0xd850_0000), 0x8000)
    }

    /// Publish firmware instructions before a secondary fetches its reset vector.
    ///
    /// The loader may leave code dirty in the boot hart's cache. A reset hart
    /// fetches instructions before it can enable snooping in `prepare_memory`.
    /// The [K3 CPU nodes](https://github.com/spacemit-com/linux-6.18/blob/0bef28bfeb51b20a62d82232de44556df942f4dc/arch/riscv/boot/dts/spacemit/k3-cpus.dtsi)
    /// specify 64-byte Zicbom blocks.
    pub fn prepare_reset_entry(self) -> Result<PhysAddr> {
        let image = LinkedImage::current()?;
        let text = image.range().start().as_usize()..image.rodata_start().as_usize();
        io_barrier();
        for addr in text.step_by(64) {
            // SAFETY: The K3 AP supports Zicbom and the block belongs to
            // the page-aligned, linked firmware text in RAM.
            unsafe {
                core::arch::asm!(
                    ".option push",
                    ".option arch, +zicbom",
                    "cbo.clean 0({addr})",
                    ".option pop",
                    addr = in(reg) addr,
                    options(nostack),
                );
            }
        }
        io_barrier();
        Ok(PhysAddr::new(reset_entry as *const () as usize))
    }

    /// Set up the boot hart before publishing the secondary reset vectors.
    pub fn init_hart(self) {
        let _irq = irq::disable_local();
        // SAFETY: Board selection identified the K3 AP and local IRQs are masked.
        unsafe { prepare_memory() };
    }
}

// Runs without a stack on secondary harts. Establish PMAs and coherency
// before the first access to shared Runtime data. Preserve the loader's ISA.
#[unsafe(naked)]
unsafe extern "C" fn prepare_memory() {
    core::arch::naked_asm!(
        "li t0, {mask}",
        "csrc {pma}, t0",
        "li t0, {attrs}",
        "csrs {pma}, t0",
        "sfence.vma",
        "csrr t0, {hart}",
        "andi t0, t0, 3",
        "li t1, 1",
        "sll t1, t1, t0",
        "li t0, {prefetch}",
        "or t1, t1, t0",
        "csrs {l2}, t1",
        "li t0, {flags}",
        "csrs {setup}, t0",
        "ret",
        mask = const Pmacfg0::REGION_MASK as usize,
        attrs = const Pmacfg0::BOOT_ATTRIBUTES as usize,
        pma = const Pmacfg0::NUMBER,
        hart = const Mhartid::NUMBER,
        prefetch = const Ml2setup::PREFETCH,
        l2 = const Ml2setup::NUMBER,
        flags = const Msetup::BOOT_FLAGS,
        setup = const Msetup::NUMBER,
    );
}

#[unsafe(naked)]
unsafe extern "C" fn reset_entry() -> ! {
    core::arch::naked_asm!(
        ".balign 4",
        ".option push",
        ".option norelax",
        "lla a0, {prepare}",
        "li a1, 0",
        ".option pop",
        "tail {entry}",
        prepare = sym prepare_memory,
        entry = sym crate::boot::reset_hart_entry,
    );
}
