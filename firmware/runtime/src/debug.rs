//! Per-hart Sdtrig discovery and programming.

use csr::{
    Read, Write,
    standard::isa::privileged::debug::{Tdata1, Tdata2, Tdata3, Tinfo, TriggerData, Tselect},
};

use crate::{Error, Result, hart::Xlen};

const MCONTROL: usize = 2;
const ICOUNT: usize = 3;
const MCONTROL6: usize = 6;
const SUPPORTED_TYPES: usize = (1 << MCONTROL) | (1 << ICOUNT) | (1 << MCONTROL6);
const TYPE_SHIFT: u32 = usize::BITS - 4;
const CHAIN: usize = 1 << 11;
const DMODE: usize = 1 << (TYPE_SHIFT - 1);

/// The control word of a supervisor-owned hardware trigger.
#[derive(Clone, Copy)]
pub struct Control(usize);

impl Control {
    /// Decodes a supervisor trigger configuration.
    pub fn from_word(word: usize, xlen: Xlen) -> Result<Self> {
        let word = control_width(word, (xlen.bytes() * 8) as u32, usize::BITS);
        let control = Self(word);
        if word & DMODE != 0 || matches!(control.kind(), 0 | 8..=11 | 15) {
            return Err(Error::InvalidArgs);
        }
        if SUPPORTED_TYPES & (1 << control.kind()) == 0 {
            return Err(Error::NotSupported);
        }
        if !control.supervisor_owned() {
            return Err(Error::InvalidArgs);
        }
        // mcontrol and mcontrol6 reserve the remaining match encodings.
        if control.kind() != ICOUNT && !matches!((word >> 7) & 0xf, 0..=5 | 8 | 9 | 12 | 13) {
            return Err(Error::InvalidArgs);
        }
        Ok(control)
    }

    const fn kind(self) -> usize {
        self.0 >> TYPE_SHIFT
    }

    /// Returns whether the control word uses the same trigger type and chain bit.
    pub fn matches(self, other: Self) -> bool {
        self.kind() == other.kind() && self.chained() == other.chained()
    }

    /// Returns whether this trigger chains to its physical successor.
    pub fn chained(self) -> bool {
        matches!(self.kind(), MCONTROL | MCONTROL6) && self.0 & CHAIN != 0
    }

    const fn supervisor_owned(self) -> bool {
        let machine = if self.kind() == ICOUNT { 1 << 9 } else { 1 << 6 };
        self.0 & (DMODE | machine) == 0 && self.action() != 1
    }

    const fn action(self) -> usize {
        if self.kind() == ICOUNT {
            self.0 & 0x3f
        } else {
            (self.0 >> 12) & 0xf
        }
    }

    // U, S, VU, VS bit positions in the respective register layouts.
    const fn mode_bits(self) -> usize {
        match self.kind() {
            ICOUNT => (3 << 6) | (3 << 25),
            MCONTROL6 => (3 << 3) | (3 << 23),
            _ => 3 << 3,
        }
    }

    /// Returns the saved U, S, VU and VS bits in that order, starting at bit zero.
    pub fn modes(self) -> usize {
        match self.kind() {
            ICOUNT => ((self.0 >> 6) & 3) | ((self.0 >> 23) & 12),
            MCONTROL6 => ((self.0 >> 3) & 3) | ((self.0 >> 21) & 12),
            _ => (self.0 >> 3) & 3,
        }
    }

    const fn writable(self) -> usize {
        // mcontrol.maskmax reports the implementation's maximum NAPOT range.
        if self.kind() == MCONTROL {
            self.0 & !(0x3f << (usize::BITS - 11))
        } else {
            self.0
        }
    }

    fn unused(self) -> bool {
        // A disabled icount trigger can have a nonzero preset count.
        let count = if self.kind() == ICOUNT { 0x3fff << 10 } else { 0 };
        self.0 & DMODE == 0
            && (matches!(self.kind(), 0 | 15)
                || self.writable() & !count == self.kind() << TYPE_SHIFT)
    }
}

/// An unused hardware slot discovered on the current hart.
#[derive(Clone, Copy)]
pub struct Trigger {
    index: usize,
    types: usize,
}

impl Trigger {
    /// Returns the physical selector value.
    pub fn index(self) -> usize {
        self.index
    }

    /// Reports whether the slot supports the requested trigger type.
    pub fn supports_type(self, control: Control) -> bool {
        self.types & (1 << control.kind()) != 0
    }

    fn with_selected<T>(self, f: impl FnOnce(&Selector) -> Result<T>) -> Result<T> {
        with_selected(|selector| {
            selector.select(self.index)?;
            f(selector)
        })
    }

    /// Reads an installed supervisor trigger in the supervisor's register layouts.
    pub fn read(self, control: Control, xlen: Xlen) -> Result<[usize; 3]> {
        self.with_selected(|selector| {
            let [tdata1, tdata2, tdata3] = selector.read()?;
            check_installed(Control(tdata1), control)?;
            Ok([
                control_width(tdata1, usize::BITS, (xlen.bytes() * 8) as u32),
                tdata2,
                extra_width(tdata3, Xlen::NATIVE, xlen),
            ])
        })
    }

    /// Installs or updates a supervisor trigger on the current hart.
    pub fn program(
        self,
        control: Control,
        tdata2: usize,
        tdata3: usize,
        xlen: Xlen,
        installed: Option<Control>,
    ) -> Result<()> {
        let (reserved, mhselect) = match xlen {
            Xlen::X32 => (7 << 20, 23),
            Xlen::X64 => ((0xff << 40) | (3 << 34), 48),
        };
        let extra = tdata3 as u64;
        // Reserved textra bits and context selectors are invalid configurations.
        if extra & reserved != 0 || extra & 3 == 3 || (extra >> mhselect) & 3 == 3 {
            return Err(Error::InvalidArgs);
        }
        let tdata3 = extra_width(tdata3, xlen, Xlen::NATIVE);
        // Sdtrig sign-extends tdata2 writes when the operand is narrower than DXLEN.
        let tdata2 = if xlen == Xlen::X32 { tdata2 as i32 as usize } else { tdata2 };
        self.with_selected(|selector| {
            let previous = selector.read_owned(installed)?;

            let updated = [control.0, tdata2, tdata3];
            let result = selector.write(updated).and_then(|()| {
                let actual = selector.read()?;
                if Control(actual[0]).writable() == control.writable() && actual[1..] == updated[1..] {
                    Ok(())
                } else {
                    Err(Error::NotSupported)
                }
            });
            if result.is_err() {
                selector.write(previous)?;
            }
            result
        })
    }

    /// Restores or clears the saved privilege bits of an installed trigger.
    pub fn set_enabled(self, control: Control, enabled: bool) -> Result<()> {
        self.with_selected(|selector| {
            let current = selector.control()?;
            check_installed(current, control)?;
            let modes = if enabled { control.0 & control.mode_bits() } else { 0 };
            selector.write_control((current.0 & !control.mode_bits()) | modes)
        })
    }

    /// Clears an installed supervisor trigger.
    pub fn clear(self, control: Control) -> Result<()> {
        self.with_selected(|selector| {
            check_installed(selector.control()?, control)?;
            selector.write([0; 3])?;
            if !selector.control()?.unused() {
                return Err(Error::NotSupported);
            }
            Ok(())
        })
    }
}

/// Visits unused hardware trigger slots on this hart in ascending selector order.
pub fn visit_triggers(mut visit: impl FnMut(Trigger)) {
    let _ = with_selected(|selector| {
        let mut previous_chains = false;
        for index in 0..256 {
            if selector.select(index).is_err() {
                break;
            }
            let control = selector.control()?;
            let types = selector.types().unwrap_or_else(|_| 1 << control.kind()) & 0xffff;
            if types == 1 {
                break;
            }
            if !previous_chains && control.unused() && types & SUPPORTED_TYPES != 0 {
                visit(Trigger { index, types });
            }
            previous_chains = control.chained();
        }
        Ok(())
    });
}

fn check_installed(current: Control, installed: Control) -> Result<()> {
    if !current.supervisor_owned() || !current.matches(installed) {
        return Err(Error::Busy);
    }
    Ok(())
}

fn control_width(word: usize, from: u32, to: u32) -> usize {
    if from == to {
        return word;
    }
    let kind_and_dmode = word >> (from - 5);
    let payload_bits = if kind_and_dmode >> 1 == MCONTROL { 21 } else { 27 };
    let mut control = (kind_and_dmode << (to - 5)) | (word & ((1 << payload_bits) - 1));
    if payload_bits == 21 {
        control |= ((word >> (from - 11)) & 0x3f) << (to - 11);
    }
    control
}

fn extra_width(word: usize, from: Xlen, to: Xlen) -> usize {
    if from == to {
        return word;
    }
    // textra32 exposes only the low bits of each textra64 field.
    let word = word as u64;
    match from {
        Xlen::X32 =>
            ((word & 0x3ffff) | (((word >> 18) & 3) << 36) | ((word >> 23) << 48)) as usize,
        Xlen::X64 =>
            ((word & 0x3ffff) | (((word >> 36) & 3) << 18) | (((word >> 48) & 0x1ff) << 23)) as usize,
    }
}

fn with_selected<T>(f: impl FnOnce(&Selector) -> Result<T>) -> Result<T> {
    if !crate::recovery::is_ready() {
        return Err(Error::NotReady);
    }
    crate::irq::with_local_disabled(|_| {
        // SAFETY: Runtime recovery is active and local interrupts cannot change tselect.
        let saved = unsafe { Tselect::try_read()? };
        let result = f(&Selector);
        // SAFETY: The same selector is still exclusively held by this scope.
        unsafe { Tselect::try_write(saved)? };
        result
    })
}

struct Selector;

impl Selector {
    fn select(&self, index: usize) -> Result<()> {
        // SAFETY: Selector operations run under recoverable local interrupt exclusion.
        unsafe {
            Tselect::try_write(index)?;
            if Tselect::try_read()? != index {
                return Err(Error::NotSupported);
            }
        }
        Ok(())
    }

    fn control(&self) -> Result<Control> {
        // SAFETY: The current hart owns the selector and Runtime recovery is active.
        Ok(Control(unsafe { Tdata1::try_read()? }.bits()))
    }

    fn types(&self) -> Result<usize> {
        // SAFETY: The current hart owns the selector and Runtime recovery is active.
        Ok(unsafe { Tinfo::try_read()? })
    }

    fn read(&self) -> Result<[usize; 3]> {
        // SAFETY: The current hart owns the selector and Runtime recovery is active.
        unsafe {
            Ok([
                self.control()?.0,
                Tdata2::try_read().unwrap_or(0),
                Tdata3::try_read().unwrap_or(0),
            ])
        }
    }

    fn read_owned(&self, installed: Option<Control>) -> Result<[usize; 3]> {
        let data = self.read()?;
        let current = Control(data[0]);
        if let Some(installed) = installed {
            check_installed(current, installed)?;
        } else if !current.unused() {
            return Err(Error::Busy);
        }
        Ok(data)
    }

    fn write_control(&self, control: usize) -> Result<()> {
        // SAFETY: The caller selected a usable supervisor trigger with recovery active.
        unsafe { Tdata1::try_write(TriggerData::from_bits(control))? };
        Ok(())
    }

    fn write(&self, [tdata1, tdata2, tdata3]: [usize; 3]) -> Result<()> {
        self.write_control(0)?;
        let current = self.control()?;
        if !matches!(current.kind(), 0 | 15) {
            // A slot may ignore a zero write and keep gating tdata2/3 by type.
            let kind = if tdata1 == 0 { current.kind() } else { Control(tdata1).kind() };
            self.write_control(kind << TYPE_SHIFT)?;
        }
        // SAFETY: The trigger is disabled and Runtime recovery handles optional registers.
        unsafe {
            if Tdata2::try_write(tdata2).is_err() && tdata2 != 0 {
                return Err(Error::NotSupported);
            }
            if Tdata3::try_write(tdata3).is_err() && tdata3 != 0 {
                return Err(Error::NotSupported);
            }
        }
        if tdata1 != 0 {
            self.write_control(tdata1)?;
        }
        Ok(())
    }
}

/// Counts triggers with `dmode == 0`, starting at selector zero and probing at most 256.
///
/// Returns zero if recovery is unavailable.
/// Enumeration ends at the first rejected selector, zero trigger type or failed CSR access.
/// If restoring `tselect` fails, the hart can retain the last selector probed.
pub fn trigger_count() -> usize {
    if !crate::recovery::is_ready() {
        return 0;
    }
    // SAFETY: Runtime trap entry is ready with mscratch and MPRV clear.
    // Local interrupt exclusion serializes the selector and data accesses.
    crate::irq::with_local_disabled(|_| unsafe {
        let Ok(saved_tselect) = Tselect::try_read() else {
            return 0;
        };
        let mut count = 0;
        for index in 0..256 {
            if Tselect::try_write(index).is_err() {
                break;
            }
            if Tselect::try_read() != Ok(index) {
                break;
            }
            let Ok(data) = Tdata1::try_read() else {
                break;
            };
            if data.trigger_type() == 0 {
                break;
            }
            if !data.dmode() {
                count += 1;
            }
        }
        let _ = Tselect::try_write(saved_tselect);
        count
    })
}
