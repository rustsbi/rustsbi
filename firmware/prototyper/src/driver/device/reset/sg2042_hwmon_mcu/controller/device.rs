//! Polling PIO transport for Synopsys DesignWare I2C controllers.
//!
//! # Shared-Bus Assumption
//!
//! Matching OpenSBI's `dw_i2c` model, Prototyper does not disable the
//! selected I2C controller in the device tree or isolate its MMIO frame via
//! PMP. It shares the controller with S-mode during boot probes and system
//! reset, assuming firmware/platform clock gating keeps the peripheral
//! clocked and supervisor software halts concurrent bus transfers before
//! invoking SBI SRST.
//!
//! # References
//!
//! - Firmware implementation: [OpenSBI DesignWare I2C driver](https://github.com/riscv-software-src/opensbi/blob/35511bc6ee1c9c17b6a89b44c52e2044bb51b979/lib/utils/i2c/dw_i2c.c)
//!   — target-address programming and FIFO polling sequence.

#![forbid(unsafe_code)]

use bitflags::bitflags;
use core::mem::{align_of, size_of};
use core::time::Duration;
use runtime::{
    Error,
    memory::{MemoryRegistry, MmioRegion},
    timer,
};

use super::super::description::I2cAddress;
use super::description::Desc;

#[repr(usize)]
#[derive(Clone, Copy)]
enum Register {
    Tar = 0x04,
    DataCmd = 0x10,
    RawIntrStat = 0x34,
    ClrTxAbrt = 0x54,
    ClrStopDet = 0x60,
    Enable = 0x6c,
    Status = 0x70,
    EnableStatus = 0x9c,
}

impl Register {
    const fn offset(self) -> usize {
        self as usize
    }
}

const REGISTER_SPAN: usize = Register::EnableStatus.offset() + size_of::<u32>();
const ENABLE_STATUS_EN: u32 = 1 << 0;

bitflags! {
    #[derive(Clone, Copy)]
    struct Status: u32 {
        const TX_FIFO_EMPTY = 1 << 2;
        const RX_FIFO_NOT_EMPTY = 1 << 3;
        const MST_ACTIVITY = 1 << 5;
    }

    #[derive(Clone, Copy)]
    struct RawIntrStat: u32 {
        const TX_ABRT = 1 << 6;
        const STOP_DET = 1 << 9;
    }

    #[derive(Clone, Copy)]
    struct DataCmd: u32 {
        const READ = 1 << 8;
        const STOP = 1 << 9;
    }
}

const TRANSFER_TIMEOUT: Duration = Duration::from_millis(10);
const NANOSECONDS_PER_SECOND: u64 = 1_000_000_000;

#[derive(Clone, Copy)]
struct Timebase(u64);

impl Timebase {
    fn new(frequency_hz: u32) -> Option<Self> {
        (frequency_hz != 0).then_some(Self(u64::from(frequency_hz)))
    }

    fn ticks_for(self, duration: Duration) -> u64 {
        let whole_seconds = duration.as_secs().saturating_mul(self.0);
        let fractional = u64::from(duration.subsec_nanos())
            .saturating_mul(self.0)
            .div_ceil(NANOSECONDS_PER_SECOND);
        whole_seconds.saturating_add(fractional)
    }

    fn elapsed(self, start: u64, duration: Duration) -> runtime::Result<bool> {
        let now = timer::now()?.ok_or(Error::IoError)?;
        Ok(now.wrapping_sub(start) >= self.ticks_for(duration))
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum DisablePolicy {
    Strict,
    TolerateAfterCompletion,
}

/// DesignWare I2C controller bound to its MMIO region and platform timebase.
pub(in super::super) struct DwI2cController {
    registers: MmioRegion,
    timebase: Timebase,
}

impl DwI2cController {
    pub(in super::super) fn init(
        description: Desc,
        memory: &mut MemoryRegistry,
    ) -> runtime::Result<Self> {
        let timebase = Timebase::new(
            description
                .timebase_frequency_hz
                .ok_or(Error::InvalidArgs)?,
        )
        .ok_or(Error::InvalidArgs)?;
        let registers = description.registers.subrange(0, REGISTER_SPAN)?;
        if !registers.start().is_aligned_to(align_of::<u32>()) {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            registers: memory.acquire(registers)?,
            timebase,
        })
    }

    #[inline]
    fn read(&self, register: Register) -> runtime::Result<u32> {
        self.registers.read(register.offset())
    }

    #[inline]
    fn write(&self, register: Register, value: u32) -> runtime::Result<()> {
        self.registers.write(register.offset(), value)
    }

    fn disable(&self) -> runtime::Result<()> {
        self.write(Register::Enable, 0)?;
        let start = timer::now()?.ok_or(Error::IoError)?;
        loop {
            if (self.read(Register::EnableStatus)? & ENABLE_STATUS_EN) == 0 {
                return Ok(());
            }
            if self.timebase.elapsed(start, TRANSFER_TIMEOUT)? {
                return Err(Error::IoError);
            }
            core::hint::spin_loop();
        }
    }

    fn drain_rx_fifo(&self) -> runtime::Result<()> {
        let start = timer::now()?.ok_or(Error::IoError)?;
        while Status::from_bits_retain(self.read(Register::Status)?)
            .contains(Status::RX_FIFO_NOT_EMPTY)
        {
            let _ = self.read(Register::DataCmd)?;
            if self.timebase.elapsed(start, TRANSFER_TIMEOUT)? {
                return Err(Error::IoError);
            }
            core::hint::spin_loop();
        }
        Ok(())
    }

    fn prepare_target(&self, device: I2cAddress) -> runtime::Result<()> {
        self.disable()?;
        let _ = self.read(Register::ClrTxAbrt)?;
        let _ = self.read(Register::ClrStopDet)?;
        self.drain_rx_fifo()?;
        self.write(Register::Tar, u32::from(device.get()))?;
        self.write(Register::Enable, 1)
    }

    fn wait_ready<F>(&self, mut done_fn: F) -> runtime::Result<()>
    where
        F: FnMut(Status, RawIntrStat) -> bool,
    {
        let start = timer::now()?.ok_or(Error::IoError)?;
        loop {
            let status = Status::from_bits_retain(self.read(Register::Status)?);
            let intr = RawIntrStat::from_bits_retain(self.read(Register::RawIntrStat)?);
            if intr.contains(RawIntrStat::TX_ABRT) {
                let _ = self.read(Register::ClrTxAbrt)?;
                return Err(Error::IoError);
            }
            if done_fn(status, intr) {
                return Ok(());
            }
            if self.timebase.elapsed(start, TRANSFER_TIMEOUT)? {
                return Err(Error::IoError);
            }
            core::hint::spin_loop();
        }
    }

    fn with_target<T, F>(
        &self,
        device: I2cAddress,
        disable_policy: DisablePolicy,
        op_fn: F,
    ) -> runtime::Result<T>
    where
        F: FnOnce(&Self) -> runtime::Result<T>,
    {
        self.prepare_target(device)?;
        match op_fn(self) {
            Ok(value) => {
                if let Err(error) = self.disable() {
                    if disable_policy == DisablePolicy::Strict {
                        return Err(error);
                    }
                    warn!("DesignWare I2C disable failed after write ({error}); continuing");
                }
                Ok(value)
            }
            Err(error) => {
                let _ = self.disable();
                Err(error)
            }
        }
    }

    /// Reads one byte from a device register.
    pub(in super::super) fn read_register(
        &self,
        device: I2cAddress,
        register: u8,
    ) -> runtime::Result<u8> {
        self.with_target(device, DisablePolicy::Strict, |ctrl| {
            ctrl.wait_ready(|status, _| status.contains(Status::TX_FIFO_EMPTY))?;
            ctrl.write(Register::DataCmd, u32::from(register))?;
            ctrl.write(Register::DataCmd, (DataCmd::READ | DataCmd::STOP).bits())?;
            ctrl.wait_ready(|status, _| status.contains(Status::RX_FIFO_NOT_EMPTY))?;
            Ok(ctrl.read(Register::DataCmd)? as u8)
        })
    }

    /// Writes one byte to a device register.
    pub(in super::super) fn write_register(
        &self,
        device: I2cAddress,
        register: u8,
        value: u8,
    ) -> runtime::Result<()> {
        // Once STOP_DET, TX_FIFO_EMPTY, and !MST_ACTIVITY confirm the write
        // has completed, tolerate a trailing disable timeout (e.g., if the
        // target MCU already begins poweroff/reboot).
        self.with_target(device, DisablePolicy::TolerateAfterCompletion, |ctrl| {
            ctrl.wait_ready(|status, _| status.contains(Status::TX_FIFO_EMPTY))?;
            ctrl.write(Register::DataCmd, u32::from(register))?;
            ctrl.write(Register::DataCmd, u32::from(value) | DataCmd::STOP.bits())?;
            ctrl.wait_ready(|status, intr| {
                intr.contains(RawIntrStat::STOP_DET)
                    && status.contains(Status::TX_FIFO_EMPTY)
                    && !status.contains(Status::MST_ACTIVITY)
            })
        })
    }
}
