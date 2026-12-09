//! Allwinner V861 C907 secondary-hart wakeup.
//!
//! # References
//!
//! - Platform source: [V861 OpenSBI platform](https://github.com/YuzukiHD/opensbi/blob/c1ea219a901ff309e88e99c4b4e66ef9a55548de/platform/generic/allwinner/sun252i-v861.c)
//!   — C907 hart count, fixed register locations, and power-on sequence.

use alloc::boxed::Box;
use runtime::{
    Error, Result,
    boot::{ColdbootHandoff, DeviceTreeView},
    hart::{
        HartId,
        wakeup::{self, ResetWakeupDevice},
    },
    memory::{MmioRegion, PhysAddr, io_barrier},
    soc::allwinner::AllwinnerV861Soc,
};

use super::{Board, BootStage, VendorDevices};

const CLOCK_CONTROL_ENABLE: u32 = 0x0001_0001;
const RESET_VECTOR_MODE_MASK: u32 = 0x3 << 8;
const RESET_VECTOR_MODE_SHIFT: u32 = 8;
const RV32_MODE: u32 = 1;
const RV64_MODE: u32 = 2;
const POWER_CLAMP_RELEASE: u32 = 3 << 3;
const POWER_SWITCH_ON: u32 = 0x11;

/// Allwinner V861 board hooks backed by Runtime's V861 SoC capability.
pub(super) struct AllwinnerV861(AllwinnerV861Soc);

impl AllwinnerV861 {
    pub(super) const fn new(soc: AllwinnerV861Soc) -> Self {
        Self(soc)
    }
}

impl Board for AllwinnerV861 {
    fn early_init(&self, stage: BootStage) -> Result<()> {
        if stage == BootStage::Cold {
            self.0.init_c907_cache();
        }
        Ok(())
    }

    fn init(
        &self,
        _fdt: &DeviceTreeView<'_>,
        _handoff: &mut ColdbootHandoff,
    ) -> Result<Option<VendorDevices>> {
        let device = HartWakeup::init(self.0)?;
        wakeup::init(Box::new(device))?;
        Ok(None)
    }
}

/// V861 reset-vector and power controls for releasing C907 harts.
struct HartWakeup {
    reset_vectors: [HartResetVector; AllwinnerV861Soc::HART_COUNT],
    power_controls: [HartPowerControl; AllwinnerV861Soc::HART_COUNT],
    reset_entry: PhysAddr,
}

struct HartResetVector(MmioRegion);

#[repr(usize)]
enum ResetVectorRegister {
    EntryLow = 0,
    EntryHigh = 4,
    Config = 8,
}

impl HartResetVector {
    fn acquire(soc: AllwinnerV861Soc, hart: usize) -> Result<Self> {
        Ok(Self(MmioRegion::acquire(soc.reset_vector(hart)?)?))
    }

    fn program(&self, entry: PhysAddr) -> Result<()> {
        let entry = entry.as_u64();
        let mode = if cfg!(target_pointer_width = "64") {
            RV64_MODE
        } else {
            RV32_MODE
        };
        let config = u32::from_le(self.0.read::<u32>(ResetVectorRegister::Config as usize)?);
        let config = (config & !RESET_VECTOR_MODE_MASK) | (mode << RESET_VECTOR_MODE_SHIFT);
        self.0
            .write(ResetVectorRegister::Config as usize, config.to_le())?;
        self.0.write(
            ResetVectorRegister::EntryLow as usize,
            (entry as u32).to_le(),
        )?;
        self.0.write(
            ResetVectorRegister::EntryHigh as usize,
            ((entry >> u32::BITS) as u32).to_le(),
        )
    }
}

struct HartPowerControl(MmioRegion);

#[repr(usize)]
enum PowerRegister {
    Clamp = 0,
    Switch = 4,
}

impl HartPowerControl {
    fn acquire(soc: AllwinnerV861Soc, hart: usize) -> Result<Self> {
        Ok(Self(MmioRegion::acquire(soc.power_control(hart)?)?))
    }

    fn power_on(&self) -> Result<()> {
        self.0
            .write(PowerRegister::Clamp as usize, POWER_CLAMP_RELEASE.to_le())?;
        self.0
            .write(PowerRegister::Switch as usize, POWER_SWITCH_ON.to_le())
    }
}

impl HartWakeup {
    fn init(soc: AllwinnerV861Soc) -> Result<Self> {
        let clock = MmioRegion::acquire(soc.c907_clock_control())?;
        let reset_vectors = [
            HartResetVector::acquire(soc, 0)?,
            HartResetVector::acquire(soc, 1)?,
        ];
        let power_controls = [
            HartPowerControl::acquire(soc, 0)?,
            HartPowerControl::acquire(soc, 1)?,
        ];
        let value = u32::from_le(clock.read::<u32>(0)?);
        clock.write(0, (value | CLOCK_CONTROL_ENABLE).to_le())?;
        io_barrier();
        Ok(Self {
            reset_vectors,
            power_controls,
            reset_entry: soc.reset_entry(),
        })
    }
}

impl ResetWakeupDevice for HartWakeup {
    fn wake_from_reset(&self, hart: HartId) -> Result<bool> {
        let hart_index = hart.raw();
        if hart_index >= AllwinnerV861Soc::HART_COUNT {
            return Err(Error::InvalidParam);
        }
        // Harts already in Runtime park in WFI and wake through an IPI.
        if hart.is_booted() {
            return Ok(false);
        }
        self.reset_vectors[hart_index].program(self.reset_entry)?;
        // Order the reset vector and the caller's start reservation before power-on.
        io_barrier();
        self.power_controls[hart_index].power_on()?;
        io_barrier();
        Ok(true)
    }
}
