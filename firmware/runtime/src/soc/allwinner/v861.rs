//! Allwinner V861 (T-Head C907) capability, fixed wakeup register windows,
//! cache-policy snapshot, and reset-entry bridge.

use core::mem::size_of;
use csr::{
    Read, ReadMode, Set, Write,
    vendor::thead::{Mccr2, Mcor, Mhcr, Mhint, Msmpr, Mxstatus},
};

use super::super::{Soc, matches_root};
use crate::{
    Error, Result,
    boot::DeviceTreeView,
    irq,
    memory::{PhysAddr, RegRange},
    sync::Once,
};

const C907_CONFIG_BUS_GATE_RESET: PhysAddr = PhysAddr::new(0x0200_1000 + 0x50c);
const RISCV_CONFIG_BASE: PhysAddr = PhysAddr::new(0x0800_8000);
const RISCV_CONFIG_HART_STRIDE: usize = 0x80;
const RESET_ENTRY_LOW_OFFSET: usize = 0x100;
const RESET_VECTOR_SPAN: usize = 3 * size_of::<u32>();
const PMC_BASE: PhysAddr = PhysAddr::new(0x0800_0000);
const PMC_HART_STRIDE: usize = 0x1000;
const POWER_CONTROL_OFFSET: usize = 0x100;
const POWER_CONTROL_SPAN: usize = 2 * size_of::<u32>();

#[derive(Clone, Copy)]
struct C907CachePolicy {
    l2: usize,
    status: Mxstatus<ReadMode>,
    hint: usize,
    cache: usize,
}

static C907_CACHE_POLICY: Once<C907CachePolicy> = Once::new();

/// Capability recognized for an Allwinner V861 (`sun252i-v861`) SoC.
#[derive(Clone, Copy)]
pub struct AllwinnerV861Soc {
    _private: (),
}

impl Soc for AllwinnerV861Soc {
    fn detect(fdt: &DeviceTreeView<'_>) -> Result<Option<Self>> {
        Ok(
            matches_root(fdt, &["allwinner,sun252i-v861", "allwinner,sun252iw1p1"])
                .then_some(Self { _private: () }),
        )
    }
}

impl AllwinnerV861Soc {
    /// Number of C907 harts on the V861 SoC.
    pub const HART_COUNT: usize = 2;

    /// Returns the validated register window for the C907 configuration bus gate.
    pub fn c907_clock_control(self) -> RegRange {
        RegRange::from_start_len(C907_CONFIG_BUS_GATE_RESET, size_of::<u32>())
            .expect("V861 C907 clock-control window is valid")
    }

    /// Returns the validated reset-vector register window for `hart`.
    pub fn reset_vector(self, hart: usize) -> Result<RegRange> {
        if hart >= Self::HART_COUNT {
            return Err(Error::InvalidParam);
        }
        let start = RISCV_CONFIG_BASE
            .checked_add(RESET_ENTRY_LOW_OFFSET + RISCV_CONFIG_HART_STRIDE * hart)
            .ok_or(Error::InvalidAddress)?;
        RegRange::from_start_len(start, RESET_VECTOR_SPAN)
    }

    /// Returns the validated PMC power-control register window for `hart`.
    pub fn power_control(self, hart: usize) -> Result<RegRange> {
        if hart >= Self::HART_COUNT {
            return Err(Error::InvalidParam);
        }
        let start = PMC_BASE
            .checked_add(PMC_HART_STRIDE * hart + POWER_CONTROL_OFFSET)
            .ok_or(Error::InvalidAddress)?;
        RegRange::from_start_len(start, POWER_CONTROL_SPAN)
    }

    /// Returns Runtime's V861 hardware reset entry address.
    pub fn reset_entry(self) -> PhysAddr {
        PhysAddr::new(reset_entry_asm as *const () as usize)
    }

    /// Enables boot C907 cache controls and captures the cache policy for reset harts.
    pub fn init_c907_cache(self) {
        const V861_CACHE_ENABLE: usize = (1 << 24) | (1 << 12);

        let _irq = irq::disable_local();
        C907_CACHE_POLICY.call_once(|| {
            // SAFETY: Coldboot confirmed V861 and owns C907 cache CSRs in M-mode.
            unsafe {
                Mhcr::write(Set(V861_CACHE_ENABLE));
                C907CachePolicy {
                    l2: Mccr2::read_unchecked(),
                    status: Mxstatus::read_unchecked(),
                    hint: Mhint::read_unchecked(),
                    cache: Mhcr::read_unchecked(),
                }
            }
        });
    }
}

unsafe extern "C" fn restore_c907_cache_on_reset() {
    let policy = *C907_CACHE_POLICY
        .get()
        .expect("V861 cache policy initialized during coldboot");
    // SAFETY: `reset_entry_asm` invalidated caches and enabled coherency with local IRQs masked.
    unsafe {
        Mccr2::write(policy.l2);
        Mxstatus::write(policy.status.into_write());
        Mhint::write(policy.hint);
        Mhcr::write(policy.cache);
    }
}

#[unsafe(naked)]
unsafe extern "C" fn prepare_c907_reset_hart() {
    core::arch::naked_asm!(
        "li t0, {invalidate}",
        "csrw {cache_operation}, t0",
        "li t0, {enable}",
        "csrw {snoop_control}, t0",
        "fence rw, rw",
        "ret",
        invalidate = const Mcor::INVALIDATE_ALL,
        cache_operation = const Mcor::NUMBER,
        enable = const Msmpr::ENABLE,
        snoop_control = const Msmpr::NUMBER,
    );
}

#[unsafe(naked)]
unsafe extern "C" fn reset_entry_asm() -> ! {
    core::arch::naked_asm!(
        ".balign 4",
        ".option push",
        ".option norelax",
        "lla a0, {prepare}",
        "lla a1, {restore}",
        ".option pop",
        "tail {entry}",
        prepare = sym prepare_c907_reset_hart,
        restore = sym restore_c907_cache_on_reset,
        entry = sym crate::boot::reset_hart_entry,
    );
}
