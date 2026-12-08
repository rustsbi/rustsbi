//! SpacemiT K1 board setup, reset vectors, and secondary-hart wakeup.
//!
//! [OpenSBI's K1 platform header] defines the SoC addresses,
//! while its [K1 platform implementation] supplies the startup sequence.
//! The [Arm CoreLink CCI-550 TRM], chapter 3, defines the CCI register semantics.
//! K1 User Manual sections 9.9.4.9.3 and 9.9.4.9.12 define `CORE_STATUS`
//! and the per-caller wakeup registers.
//!
//! [OpenSBI's K1 platform header]: https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/platform/generic/include/spacemit/k1.h
//! [K1 platform implementation]: https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/platform/generic/spacemit/k1.c
//! [Arm CoreLink CCI-550 TRM]: https://documentation-service.arm.com/static/5e7dd450cbfe76649ba52b0c

use alloc::{boxed::Box, vec::Vec};
use core::mem::size_of;
use runtime::{
    Error, Result,
    boot::DeviceTreeView,
    hart::{
        HartId,
        wakeup::{self, ResetWakeupDevice},
    },
    memory::{MmioRegion, PhysAddr, PhysAddrRange, RegRange, io_barrier},
    soc::spacemit::SpacemitK1Soc,
};

use super::Board;
use crate::{driver::cci::Cci550, sbi::vendor::Vendor};

const CLUSTER_COUNT: usize = 2;
const HARTS_PER_CLUSTER: usize = 4;
const TOTAL_HARTS: usize = CLUSTER_COUNT * HARTS_PER_CLUSTER;

const CIU_CLUSTER_RESET_OFFSETS: [usize; CLUSTER_COUNT] = [0x1b0, 0x2b0];
const RESET_ADDR_LOW_OFFSET: usize = 0x00;
const RESET_ADDR_HIGH_OFFSET: usize = 0x04;

const APMU_CORE_STATUS_OFFSET: usize = 0x90;
const APMU_CLUSTER0_WAKEUP_OFFSET: usize = 0x12c;
const APMU_CLUSTER1_WAKEUP_OFFSET: usize = 0x324;
const CORE_STATUS_C2_BASE_BIT: usize = 6;
const CORE_STATUS_CLUSTER_STRIDE_BITS: usize = 16;
const CORE_STATUS_HART_STRIDE_BITS: usize = 3;

/// SpacemiT K1 board hooks backed by Runtime's K1 SoC capability.
pub(super) struct SpacemitK1(SpacemitK1Soc);

impl SpacemitK1 {
    pub(super) const fn new(soc: SpacemitK1Soc) -> Self {
        Self(soc)
    }
}

impl Board for SpacemitK1 {
    fn early_init(&self, _uses_plmt_timer: bool) -> Result<Option<u64>> {
        self.0.init_hart();
        Ok(None)
    }

    fn init(
        &self,
        _fdt: &DeviceTreeView<'_>,
        _pmp_deny: &mut Vec<PhysAddrRange>,
    ) -> Result<Option<Vendor>> {
        // A failed MMIO claim must leave the K1 hardware state untouched.
        let wakeup = HartWakeup::acquire(self.0.apmu())?;
        let reset_vectors = ResetVectorRegisters::acquire(self.0.ciu())?;
        let cci = Cci550::init(self.0.cci(), [0, 1])?;

        reset_vectors.program(self.0.reset_entry())?;
        cci.enable_coherency()?;
        wakeup::init(Box::new(wakeup))?;
        Ok(None)
    }

    fn warm_init(&self) -> Result<()> {
        self.0.init_hart();
        Ok(())
    }
}

struct ResetVectorRegisters([MmioRegion; CLUSTER_COUNT]);

impl ResetVectorRegisters {
    fn acquire(ciu: RegRange) -> Result<Self> {
        let clusters = [
            MmioRegion::acquire(ciu.subrange(CIU_CLUSTER_RESET_OFFSETS[0], 2 * size_of::<u32>())?)?,
            MmioRegion::acquire(ciu.subrange(CIU_CLUSTER_RESET_OFFSETS[1], 2 * size_of::<u32>())?)?,
        ];
        Ok(Self(clusters))
    }

    fn program(&self, entry: PhysAddr) -> Result<()> {
        let address = entry.as_u64();
        for cluster in &self.0 {
            cluster.write(RESET_ADDR_LOW_OFFSET, address as u32)?;
            cluster.write(RESET_ADDR_HIGH_OFFSET, (address >> u32::BITS) as u32)?;
        }
        Ok(())
    }
}

struct HartWakeup {
    status: MmioRegion,
    controls: [MmioRegion; CLUSTER_COUNT],
}

impl HartWakeup {
    fn acquire(apmu: RegRange) -> Result<Self> {
        let status =
            MmioRegion::acquire(apmu.subrange(APMU_CORE_STATUS_OFFSET, size_of::<u32>())?)?;
        let cluster0 = MmioRegion::acquire(apmu.subrange(
            APMU_CLUSTER0_WAKEUP_OFFSET,
            HARTS_PER_CLUSTER * size_of::<u32>(),
        )?)?;
        let cluster1 = MmioRegion::acquire(apmu.subrange(
            APMU_CLUSTER1_WAKEUP_OFFSET,
            HARTS_PER_CLUSTER * size_of::<u32>(),
        )?)?;
        Ok(Self {
            status,
            controls: [cluster0, cluster1],
        })
    }

    fn is_in_reset(&self, hart_id: usize) -> Result<bool> {
        let c2_bit = CORE_STATUS_C2_BASE_BIT
            + (hart_id / HARTS_PER_CLUSTER) * CORE_STATUS_CLUSTER_STRIDE_BITS
            + (hart_id % HARTS_PER_CLUSTER) * CORE_STATUS_HART_STRIDE_BITS;
        Ok(self.status.read::<u32>(0)? & (1 << c2_bit) != 0)
    }
}

impl ResetWakeupDevice for HartWakeup {
    fn wake_from_reset(&self, hart: HartId) -> Result<bool> {
        let hart_id = hart.raw();
        let caller = HartId::current().raw();
        if hart_id >= TOTAL_HARTS || caller >= TOTAL_HARTS {
            return Err(Error::InvalidParam);
        }
        if !self.is_in_reset(hart_id)? {
            return Ok(false);
        }

        // Order firmware state and the reset vector before the wake request.
        io_barrier();
        // Each caller writes its own register. Hardware clears wake-request bits,
        // and writing zero has no effect, so a read-modify-write would be incorrect.
        self.controls[caller / HARTS_PER_CLUSTER].write(
            (caller % HARTS_PER_CLUSTER) * size_of::<u32>(),
            1u32 << hart_id,
        )?;
        io_barrier();
        Ok(true)
    }
}
