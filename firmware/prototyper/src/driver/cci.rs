//! Arm CoreLink CCI-550 coherency control.
//!
//! Platform code supplies the register window and selected slave interfaces.
//! Register fields and sequencing follow the [Arm CoreLink CCI-550 TRM],
//! sections 3.2, 3.3.3, and 3.3.10.
//!
//! [Arm CoreLink CCI-550 TRM]: https://documentation-service.arm.com/static/5e7dd450cbfe76649ba52b0c

use bitflags::bitflags;
use core::mem::size_of;
use runtime::{
    Error, Result,
    memory::{MmioRegion, RegRange, io_barrier},
};

const STATUS_OFFSET: usize = 0xc;
const INTERFACE_STRIDE: usize = 0x1000;
const MAX_SLAVE_INTERFACES: usize = 7;

bitflags! {
    #[derive(Clone, Copy)]
    struct Status: u32 {
        /// Indicates a coherency change is still in progress.
        const CHANGE_PENDING = 1 << 0;
    }

    #[derive(Clone, Copy)]
    struct SnoopControl: u32 {
        /// Enables snoops on the slave interface.
        const ENABLE_SNOOPS = 1 << 0;
        /// Enables DVM messages on the slave interface.
        const ENABLE_DVMS = 1 << 1;
    }
}

struct StatusRegister(MmioRegion);

impl StatusRegister {
    fn acquire(registers: RegRange) -> Result<Self> {
        Ok(Self(MmioRegion::acquire(
            registers.subrange(STATUS_OFFSET, size_of::<u32>())?,
        )?))
    }

    fn change_pending(&self) -> Result<bool> {
        Ok(Status::from_bits_retain(self.0.read::<u32>(0)?).contains(Status::CHANGE_PENDING))
    }
}

struct SnoopControlRegister(MmioRegion);

impl SnoopControlRegister {
    fn acquire(registers: RegRange, interface: usize) -> Result<Self> {
        if interface >= MAX_SLAVE_INTERFACES {
            return Err(Error::InvalidParam);
        }
        let control = registers.subrange((interface + 1) * INTERFACE_STRIDE, size_of::<u32>())?;
        Ok(Self(MmioRegion::acquire(control)?))
    }

    fn enable(&self, control: SnoopControl) -> Result<()> {
        self.0.write(0, control.bits())
    }
}

/// CCI-550 coherency control for the slave interfaces selected by the platform.
pub(crate) struct Cci550<const N: usize> {
    status: StatusRegister,
    snoop_control: [SnoopControlRegister; N],
}

impl<const N: usize> Cci550<N> {
    /// Acquires the register windows for the selected slave interfaces.
    pub(crate) fn init(registers: RegRange, interfaces: [usize; N]) -> Result<Self> {
        let status = StatusRegister::acquire(registers)?;
        let snoop_control = core::array::try_from_fn(|index| {
            SnoopControlRegister::acquire(registers, interfaces[index])
        })?;
        Ok(Self {
            status,
            snoop_control,
        })
    }

    /// Enables coherency on every selected interface and waits for each change to clear.
    pub(crate) fn enable_coherency(&self) -> Result<()> {
        let enable = SnoopControl::ENABLE_SNOOPS | SnoopControl::ENABLE_DVMS;
        for control in &self.snoop_control {
            control.enable(enable)?;
            // Order the preceding MMIO write before the status poll.
            io_barrier();
            while self.status.change_pending()? {
                core::hint::spin_loop();
            }
        }
        Ok(())
    }
}
