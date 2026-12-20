//! Per-hart Sdtrig debug-trigger discovery and stateful programming.

mod control;

use alloc::vec::Vec;
use csr::{
    Read, Write,
    standard::isa::privileged::debug::{Tdata1, Tdata2, Tdata3, Tinfo, TriggerData, Tselect},
};

pub use control::{TriggerControl, TriggerRegs};

use crate::{
    Error, Result,
    hart::{HartId, Xlen},
    irq,
};
use control::{SUPPORTED_TYPES, TYPE_DISABLED, TYPE_NONE, TYPE_SHIFT, decode_operands};

/// A physical Sdtrig hardware trigger slot owned by a specific hart.
///
/// Tracks the currently installed supervisor configuration so callers do not
/// need to duplicate slot state externally.
pub struct Trigger {
    owner: HartId,
    index: usize,
    types: usize,
    installed: Option<TriggerControl>,
}

impl Trigger {
    /// Returns the physical `tselect` index of this trigger slot.
    #[inline]
    pub const fn index(&self) -> usize {
        self.index
    }

    /// Returns the currently installed supervisor control word, if any.
    #[inline]
    pub const fn installed(&self) -> Option<TriggerControl> {
        self.installed
    }

    /// Reports whether this slot supports the requested trigger type.
    #[inline]
    pub const fn supports_type(&self, control: TriggerControl) -> bool {
        self.types & (1 << control.kind()) != 0
    }

    /// Checks whether the hardware accepts `control` in this slot, restoring prior state.
    pub fn supports_configuration(&self, control: TriggerControl) -> bool {
        self.supports_type(control)
            && self
                .with_slot(|| {
                    let previous = read_owned_regs(self.installed)?;
                    if TriggerControl::from_raw(previous.tdata1).writable() == control.writable() {
                        return Ok(true);
                    }
                    let probe = TriggerRegs {
                        tdata1: control.bits(),
                        tdata2: 0,
                        tdata3: 0,
                    };
                    let result = write_regs(probe).and_then(|()| read_control());
                    write_regs(previous)?;
                    Ok(result.is_ok_and(|actual| actual.writable() == control.writable()))
                })
                .unwrap_or(false)
    }

    /// Reads an installed trigger in the supervisor's register width layout.
    pub fn read(&self, xlen: Xlen) -> Result<TriggerRegs> {
        let installed = self.installed.ok_or(Error::InvalidState)?;
        self.with_slot(|| {
            let regs = read_regs()?;
            check_installed(TriggerControl::from_raw(regs.tdata1), installed)?;
            Ok(regs.to_supervisor(xlen))
        })
    }

    /// Installs or updates this trigger on its owning hart.
    pub fn program(
        &mut self,
        control: TriggerControl,
        tdata2: usize,
        tdata3: usize,
        xlen: Xlen,
    ) -> Result<()> {
        let updated = decode_operands(control, tdata2, tdata3, xlen)?;
        self.with_slot(|| {
            let previous = read_owned_regs(self.installed)?;
            let result = write_regs(updated).and_then(|()| {
                let actual = read_regs()?;
                if TriggerControl::from_raw(actual.tdata1).writable() == control.writable()
                    && actual.tdata2 == updated.tdata2
                    && actual.tdata3 == updated.tdata3
                {
                    Ok(())
                } else {
                    Err(Error::NotSupported)
                }
            });
            if result.is_err() {
                let _ = write_regs(previous);
            }
            result
        })?;
        self.installed = Some(control);
        Ok(())
    }

    /// Enables or disables the saved privilege mode bits of an installed trigger.
    pub fn set_enabled(&self, enabled: bool) -> Result<()> {
        let installed = self.installed.ok_or(Error::InvalidState)?;
        self.with_slot(|| {
            let current = read_control()?;
            check_installed(current, installed)?;
            let modes = if enabled {
                installed.bits() & installed.mode_bits()
            } else {
                0
            };
            write_control((current.bits() & !installed.mode_bits()) | modes)
        })
    }

    /// Clears an installed trigger and releases its hardware slot.
    pub fn clear(&mut self) -> Result<()> {
        let installed = self.installed.ok_or(Error::InvalidState)?;
        self.with_slot(|| {
            check_installed(read_control()?, installed)?;
            write_regs(TriggerRegs::ZERO)?;
            if !read_control()?.unused() {
                return Err(Error::NotSupported);
            }
            Ok(())
        })?;
        self.installed = None;
        Ok(())
    }

    fn with_slot<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.owner != HartId::current() {
            return Err(Error::InvalidState);
        }
        with_tselect(Some(self.index), f)
    }
}

/// Discovers unused, supervisor-usable hardware triggers on the current hart.
pub fn discover_triggers() -> Vec<Trigger> {
    let owner = HartId::current();
    let mut triggers = Vec::new();
    let _ = with_tselect(None, || {
        let mut previous_chains = false;
        for index in 0..256 {
            if select_slot(index).is_err() {
                break;
            }
            let control = read_control()?;
            // SAFETY: Local IRQs are masked and `.ex_table` handles optional `tinfo`.
            let types =
                unsafe { Tinfo::try_read() }.unwrap_or_else(|_| 1 << control.kind()) & 0xffff;
            if types == 1 << TYPE_NONE {
                break;
            }
            if !previous_chains && control.unused() && types & SUPPORTED_TYPES != 0 {
                triggers.push(Trigger {
                    owner,
                    index,
                    types,
                    installed: None,
                });
            }
            previous_chains = control.chained();
        }
        Ok(())
    });
    triggers
}

fn with_tselect<T>(index: Option<usize>, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let _irq = irq::disable_local();
    // SAFETY: Local IRQs are masked and `.ex_table` handles absent Sdtrig CSRs.
    let saved = unsafe { Tselect::try_read() }.map_err(|_| Error::NotSupported)?;
    // Single-slot operations never change the selector themselves.
    if index == Some(saved) {
        return f();
    }
    let result = index.map_or(Ok(()), select_slot).and_then(|()| f());
    // SAFETY: Restores the selector saved above on the same hart.
    let _ = unsafe { Tselect::try_write(saved) };
    result
}

fn select_slot(index: usize) -> Result<()> {
    // SAFETY: Runs inside `with_tselect` with local IRQs masked.
    unsafe {
        Tselect::try_write(index).map_err(|_| Error::NotSupported)?;
        if Tselect::try_read().map_err(|_| Error::NotSupported)? != index {
            return Err(Error::NotSupported);
        }
    }
    Ok(())
}

fn read_control() -> Result<TriggerControl> {
    // SAFETY: Runs inside `with_tselect` with local IRQs masked.
    unsafe { Tdata1::try_read() }
        .map(TriggerControl::from_data)
        .map_err(|_| Error::NotSupported)
}

fn write_control(bits: usize) -> Result<()> {
    // SAFETY: Runs inside `with_tselect` with local IRQs masked.
    unsafe { Tdata1::try_write(TriggerData::from_bits(bits)) }.map_err(|_| Error::NotSupported)
}

fn read_regs() -> Result<TriggerRegs> {
    // SAFETY: Runs inside `with_tselect` with local IRQs masked.
    unsafe {
        Ok(TriggerRegs {
            tdata1: read_control()?.bits(),
            tdata2: Tdata2::try_read().unwrap_or(0),
            tdata3: Tdata3::try_read().unwrap_or(0),
        })
    }
}

fn read_owned_regs(installed: Option<TriggerControl>) -> Result<TriggerRegs> {
    let regs = read_regs()?;
    let current = TriggerControl::from_raw(regs.tdata1);
    if let Some(installed) = installed {
        check_installed(current, installed)?;
    } else if !current.unused() {
        return Err(Error::Failed);
    }
    Ok(regs)
}

fn write_regs(regs: TriggerRegs) -> Result<()> {
    write_control(0)?;
    let current = read_control()?;
    if !matches!(current.kind(), TYPE_NONE | TYPE_DISABLED) {
        // A slot may ignore a zero write and keep gating `tdata2`/`tdata3` by type.
        let kind = if regs.tdata1 == 0 {
            current.kind()
        } else {
            TriggerControl::from_raw(regs.tdata1).kind()
        };
        write_control(kind << TYPE_SHIFT)?;
    }
    // SAFETY: Trigger is disabled and `.ex_table` handles absent `tdata2`/`tdata3`.
    unsafe {
        if Tdata2::try_write(regs.tdata2).is_err() && regs.tdata2 != 0 {
            return Err(Error::NotSupported);
        }
        if Tdata3::try_write(regs.tdata3).is_err() && regs.tdata3 != 0 {
            return Err(Error::NotSupported);
        }
    }
    if regs.tdata1 != 0 {
        write_control(regs.tdata1)?;
    }
    Ok(())
}

fn check_installed(current: TriggerControl, installed: TriggerControl) -> Result<()> {
    if !current.supervisor_owned() || !current.matches(installed) {
        return Err(Error::Failed);
    }
    Ok(())
}
