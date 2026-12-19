//! Supervisor feature controls (`menvcfg` and `medeleg`) for the current hart.

mod pointer_masking;

use core::{
    cell::Cell,
    sync::atomic::{AtomicU8, Ordering},
};
use csr::{
    Clear, Set, Write,
    standard::isa::{
        privileged::machine::{self, Menvcfg, MenvcfgBit},
        values::trap::{Exception, ExceptionSet},
    },
};

use super::{HartId, IsaExtensions, hart_local};
use crate::{
    Error, Result, instruction,
    irq::{self, DisabledLocalIrqGuard},
};

const MISALIGNED_DELEGATION: u64 =
    (1 << Exception::LoadMisaligned.code()) | (1 << Exception::StoreMisaligned.code());

enum ApplyError {
    Rejected(Error),
    RollbackFailed,
}

hart_local! {
    /// Cross-hart read-only bitmask of supported [`SupervisorFeature`] slots published at startup.
    static SUPPORTED_MASK: AtomicU8 = AtomicU8::new(0);
    /// Current-hart bitmask of locked [`SupervisorFeature`] slots.
    static LOCKED_MASK: Cell<u8> = Cell::new(0);
}

impl HartId {
    /// Reports whether this hart was observed to support `feature` during startup probing.
    #[inline]
    pub fn supports_supervisor_feature(self, feature: SupervisorFeature) -> bool {
        SUPPORTED_MASK.get(self).load(Ordering::Acquire) & feature.bit() != 0
    }
}

/// Reports whether `menvcfg.DTE` (supervisor double-trap reporting) is currently enabled.
pub(crate) fn double_trap_enabled() -> bool {
    // SAFETY: Caller runs inside trap dispatch with `.ex_table` active and local IRQs masked.
    unsafe { machine::try_read_menvcfg_bit(Menvcfg::DTE) }.unwrap_or(false)
}

/// Establishes supervisor feature defaults and clears locks for a physical hart startup.
///
/// # Safety
///
/// Run on an S-mode-capable hart in M-mode while startup owns its feature
/// configuration and `.ex_table` recovery is active.
pub(crate) unsafe fn init_current(
    extensions: IsaExtensions,
    irq: &DisabledLocalIrqGuard,
) -> Result<()> {
    let has_svade = extensions.contains(IsaExtensions::SVADE);
    let has_svadu = extensions.contains(IsaExtensions::SVADU);
    let mut supported = 0u8;
    for feature in SupervisorFeature::ALL {
        match feature.initialize(has_svade, has_svadu, irq) {
            Ok(true) => supported |= feature.bit(),
            Ok(false) | Err(Error::NotSupported) => {}
            Err(error) => return Err(error),
        }
    }
    LOCKED_MASK.get_with(irq).set(0);
    SUPPORTED_MASK.current().store(supported, Ordering::Release);
    Ok(())
}

/// A hardware-controlled supervisor feature toggled through `menvcfg` or `medeleg`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SupervisorFeature {
    /// Delegate misaligned load/store exceptions directly to S-mode.
    MisalignedDelegation = 0,
    /// Enable Zicfilp supervisor landing pads (`menvcfg.LPE`).
    LandingPad = 1,
    /// Enable Zicfiss supervisor shadow stacks (`menvcfg.SSE`).
    ShadowStack = 2,
    /// Enable Ssdbltrp supervisor double-trap reporting (`menvcfg.DTE`).
    DoubleTrap = 3,
    /// Enable Svadu hardware PTE accessed/dirty bit updating (`menvcfg.ADUE`).
    PteAdUpdating = 4,
    /// Configure Smnpm supervisor pointer-masking width (`menvcfg.PMM`).
    PointerMasking = 5,
}

impl SupervisorFeature {
    const ALL: [Self; 6] = [
        Self::MisalignedDelegation,
        Self::LandingPad,
        Self::ShadowStack,
        Self::DoubleTrap,
        Self::PteAdUpdating,
        Self::PointerMasking,
    ];

    const fn bit(self) -> u8 {
        1u8 << (self as u8)
    }

    /// Reports whether startup detected this feature on the current hart.
    #[inline]
    pub(crate) fn is_supported(self) -> bool {
        SUPPORTED_MASK.current().load(Ordering::Acquire) & self.bit() != 0
    }

    /// Reads the current value of this feature on the current hart.
    pub fn get(self) -> Result<usize> {
        let irq = irq::disable_local();
        if !self.is_supported() {
            return Err(Error::NotSupported);
        }
        self.read_value(&irq)
    }

    /// Updates and verifies this feature on the current hart without locking it.
    pub fn set(self, value: usize) -> Result<()> {
        self.update(value, false)
    }

    /// Updates, verifies, and locks this feature on the current hart against further changes.
    pub fn set_and_lock(self, value: usize) -> Result<()> {
        self.update(value, true)
    }

    fn update(self, value: usize, lock: bool) -> Result<()> {
        let irq = irq::disable_local();
        if !self.is_supported() {
            return Err(Error::NotSupported);
        }
        let locked_cell = LOCKED_MASK.get_with(&irq);
        let locked = locked_cell.get() & self.bit() != 0;
        match self.apply(value, locked, &irq) {
            Ok(()) => {}
            Err(ApplyError::Rejected(error)) => return Err(error),
            Err(ApplyError::RollbackFailed) => {
                // SAFETY: Current hart is in M-mode and hardware state could not be restored.
                unsafe { instruction::halt_hart() };
            }
        }
        if lock {
            locked_cell.set(locked_cell.get() | self.bit());
        }
        Ok(())
    }

    fn initialize(self, svade: bool, svadu: bool, irq: &DisabledLocalIrqGuard) -> Result<bool> {
        if self == Self::PteAdUpdating && !(svade && svadu) {
            if svade || svadu {
                self.apply(usize::from(svadu), false, irq)
                    .map_err(|err| match err {
                        ApplyError::Rejected(error) => error,
                        ApplyError::RollbackFailed => Error::Io,
                    })?;
            }
            return Ok(false);
        }
        self.probe(irq)?;
        Ok(true)
    }

    fn validate_value(self, value: usize) -> Result<()> {
        match self {
            Self::PointerMasking => pointer_masking::validate(value),
            _ if value <= 1 => Ok(()),
            _ => Err(Error::InvalidParam),
        }
    }

    fn read_value(self, irq: &DisabledLocalIrqGuard) -> Result<usize> {
        match self {
            Self::LandingPad => read_env_bool(Menvcfg::LPE, irq).map(usize::from),
            Self::ShadowStack => read_env_bool(Menvcfg::SSE, irq).map(usize::from),
            Self::DoubleTrap => read_env_bool(Menvcfg::DTE, irq).map(usize::from),
            Self::PteAdUpdating => read_env_bool(Menvcfg::ADUE, irq).map(usize::from),
            Self::MisalignedDelegation => {
                let bits = machine::read_medeleg_word().bits() & MISALIGNED_DELEGATION;
                match bits {
                    0 => Ok(0),
                    MISALIGNED_DELEGATION => Ok(1),
                    _ => Err(Error::NotSupported),
                }
            }
            Self::PointerMasking => pointer_masking::read(irq),
        }
    }

    fn write_value(self, value: usize, irq: &DisabledLocalIrqGuard) -> Result<()> {
        match self {
            Self::LandingPad => write_env_bool(Menvcfg::LPE, value != 0, irq),
            Self::ShadowStack => write_env_bool(Menvcfg::SSE, value != 0, irq),
            Self::DoubleTrap => write_env_bool(Menvcfg::DTE, value != 0, irq),
            Self::PteAdUpdating => {
                write_env_bool(Menvcfg::ADUE, value != 0, irq)?;
                instruction::synchronize_translations(irq);
                Ok(())
            }
            Self::MisalignedDelegation => {
                let current = machine::read_medeleg_word().bits();
                let updated = if value == 0 {
                    current & !MISALIGNED_DELEGATION
                } else {
                    current | MISALIGNED_DELEGATION
                };
                // SAFETY: Startup established S-mode and Runtime owns local delegation.
                unsafe { machine::write_medeleg_word(ExceptionSet::from_bits(updated)) };
                Ok(())
            }
            Self::PointerMasking => pointer_masking::write(value, irq),
        }
    }

    fn write_verified(self, value: usize, irq: &DisabledLocalIrqGuard) -> bool {
        self.write_value(value, irq).is_ok() && self.read_value(irq) == Ok(value)
    }

    fn restore(self, value: usize, irq: &DisabledLocalIrqGuard) -> bool {
        self.read_value(irq) == Ok(value) || self.write_verified(value, irq)
    }

    fn write_or_rollback(
        self,
        original: usize,
        value: usize,
        irq: &DisabledLocalIrqGuard,
    ) -> core::result::Result<(), ApplyError> {
        if self.write_verified(value, irq) {
            return Ok(());
        }
        if self.restore(original, irq) {
            Err(ApplyError::Rejected(Error::NotSupported))
        } else {
            Err(ApplyError::RollbackFailed)
        }
    }

    fn probe(self, irq: &DisabledLocalIrqGuard) -> Result<()> {
        let original = self.read_value(irq)?;
        if original != 0 && !self.write_verified(0, irq) {
            if !self.restore(original, irq) {
                return Err(Error::Io);
            }
            return Err(Error::NotSupported);
        }

        let probe_values: &[usize] = match self {
            Self::PointerMasking => pointer_masking::probe_values(),
            _ => &[1],
        };
        for &candidate in probe_values {
            let accepted = self.write_verified(candidate, irq);
            if !self.restore(0, irq) {
                if !self.restore(original, irq) {
                    return Err(Error::Io);
                }
                return Err(Error::NotSupported);
            }
            if accepted {
                return Ok(());
            }
        }
        Err(Error::NotSupported)
    }

    fn apply(
        self,
        value: usize,
        locked: bool,
        irq: &DisabledLocalIrqGuard,
    ) -> core::result::Result<(), ApplyError> {
        let original = self.read_value(irq).map_err(ApplyError::Rejected)?;
        if locked {
            return if original == value {
                Ok(())
            } else {
                Err(ApplyError::Rejected(Error::DeniedLocked))
            };
        }
        self.validate_value(value).map_err(ApplyError::Rejected)?;
        if original == value {
            return Ok(());
        }
        self.write_or_rollback(original, value, irq)
    }
}

fn read_env_bool<const BIT: u32>(
    field: MenvcfgBit<BIT>,
    _irq: &DisabledLocalIrqGuard,
) -> Result<bool> {
    // SAFETY: Local IRQs are excluded and `.ex_table` recovers optional CSR faults.
    unsafe { machine::try_read_menvcfg_bit(field) }.map_err(|_| Error::NotSupported)
}

fn write_env_bool<const BIT: u32>(
    field: MenvcfgBit<BIT>,
    enabled: bool,
    _irq: &DisabledLocalIrqGuard,
) -> Result<()> {
    // SAFETY: Local IRQs are excluded and atomic bit writes preserve other fields.
    unsafe {
        if enabled {
            Menvcfg::try_write(Set(field))
        } else {
            Menvcfg::try_write(Clear(field))
        }
    }
    .map_err(|_| Error::NotSupported)
}
