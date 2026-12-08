//! Pure Sdtrig trigger-control bitfield decoding, validation, and width translation.

use csr::standard::isa::privileged::debug::TriggerData;

use crate::{Error, Result, hart::Xlen};

// Sdtrig v1.0 `tdata1.type` encodings.
pub(super) const TYPE_NONE: usize = 0;
const TYPE_MCONTROL: usize = 2;
const TYPE_ICOUNT: usize = 3;
const TYPE_MCONTROL6: usize = 6;
pub(super) const TYPE_DISABLED: usize = 15;
pub(super) const SUPPORTED_TYPES: usize =
    (1 << TYPE_MCONTROL) | (1 << TYPE_ICOUNT) | (1 << TYPE_MCONTROL6);

pub(super) const TYPE_SHIFT: u32 = usize::BITS - 4;
const ACTION_DEBUG_MODE: usize = 1;

// `mcontrol` / `mcontrol6` field bit positions.
const MCONTROL_CHAIN: usize = 1 << 11;
const MCONTROL_MACHINE: usize = 1 << 6;
const MCONTROL_MATCH_SHIFT: u32 = 7;
const MCONTROL_ACTION_SHIFT: u32 = 12;
const MCONTROL_MASKMAX_SHIFT: u32 = usize::BITS - 11;
const MCONTROL_MODES_LOW: usize = 0b11 << 3;
const MCONTROL6_MODES_HIGH: usize = 0b11 << 23;

// `icount` field bit positions.
const ICOUNT_MACHINE: usize = 1 << 9;
const ICOUNT_COUNT_MASK: usize = 0x3fff << 10;
const ICOUNT_MODES_LOW: usize = 0b11 << 6;
const ICOUNT_MODES_HIGH: usize = 0b11 << 25;

// `textra32` / `textra64` reserved masks and `mhselect` shifts.
const TEXTRA32_RESERVED: u64 = 0b111 << 20;
const TEXTRA32_MHSELECT_SHIFT: u32 = 23;
const TEXTRA64_RESERVED: u64 = (0xff << 40) | (0b11 << 34);
const TEXTRA64_MHSELECT_SHIFT: u32 = 48;

/// Snapshot of a hardware trigger's `tdata1`..`tdata3` registers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TriggerRegs {
    /// Control word (`tdata1`).
    pub tdata1: usize,
    /// Primary match/address operand (`tdata2`).
    pub tdata2: usize,
    /// Extra match/context operand (`tdata3`).
    pub tdata3: usize,
}

impl TriggerRegs {
    pub(super) const ZERO: Self = Self {
        tdata1: 0,
        tdata2: 0,
        tdata3: 0,
    };

    /// Encodes a native register snapshot into the supervisor's XLEN layout.
    pub(super) fn to_supervisor(self, xlen: Xlen) -> Self {
        Self {
            tdata1: control_width(self.tdata1, usize::BITS, (xlen.bytes() * 8) as u32),
            tdata2: self.tdata2,
            tdata3: extra_width(self.tdata3, Xlen::NATIVE, xlen),
        }
    }
}

/// Validated control word (`tdata1`) of a supervisor-owned hardware trigger.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TriggerControl(TriggerData);

impl TriggerControl {
    pub(super) const fn from_data(data: TriggerData) -> Self {
        Self(data)
    }

    pub(super) const fn from_raw(bits: usize) -> Self {
        Self(TriggerData::from_bits(bits))
    }

    pub(super) const fn bits(self) -> usize {
        self.0.bits()
    }

    /// Decodes and validates a supervisor trigger control word for `xlen`.
    pub fn from_word(word: usize, xlen: Xlen) -> Result<Self> {
        let word = control_width(word, (xlen.bytes() * 8) as u32, usize::BITS);
        let control = Self::from_raw(word);
        if control.0.dmode() || matches!(control.kind(), TYPE_NONE | 8..=11 | TYPE_DISABLED) {
            return Err(Error::InvalidParam);
        }
        if SUPPORTED_TYPES & (1 << control.kind()) == 0 {
            return Err(Error::NotSupported);
        }
        if !control.supervisor_owned() {
            return Err(Error::InvalidParam);
        }
        if control.kind() != TYPE_ICOUNT
            && !matches!(
                (word >> MCONTROL_MATCH_SHIFT) & 0xf,
                0..=5 | 8 | 9 | 12 | 13
            )
        {
            return Err(Error::InvalidParam);
        }
        Ok(control)
    }

    pub(super) const fn kind(self) -> usize {
        self.0.trigger_type() as usize
    }

    /// Returns whether two controls have the same trigger type and chain bit.
    pub const fn matches(self, other: Self) -> bool {
        self.kind() == other.kind() && self.chained() == other.chained()
    }

    /// Returns whether this trigger chains to its physical successor.
    pub const fn chained(self) -> bool {
        matches!(self.kind(), TYPE_MCONTROL | TYPE_MCONTROL6) && self.bits() & MCONTROL_CHAIN != 0
    }

    pub(super) const fn supervisor_owned(self) -> bool {
        let machine = if self.kind() == TYPE_ICOUNT {
            ICOUNT_MACHINE
        } else {
            MCONTROL_MACHINE
        };
        !self.0.dmode() && self.bits() & machine == 0 && self.action() != ACTION_DEBUG_MODE
    }

    const fn action(self) -> usize {
        if self.kind() == TYPE_ICOUNT {
            self.bits() & 0x3f
        } else {
            (self.bits() >> MCONTROL_ACTION_SHIFT) & 0xf
        }
    }

    pub(super) const fn mode_bits(self) -> usize {
        match self.kind() {
            TYPE_ICOUNT => ICOUNT_MODES_LOW | ICOUNT_MODES_HIGH,
            TYPE_MCONTROL6 => MCONTROL_MODES_LOW | MCONTROL6_MODES_HIGH,
            _ => MCONTROL_MODES_LOW,
        }
    }

    /// Returns the saved U, S, VU and VS bits in that order, starting at bit zero.
    pub const fn modes(self) -> usize {
        let raw = self.bits();
        match self.kind() {
            TYPE_ICOUNT => ((raw >> 6) & 0b11) | ((raw >> 23) & 0b1100),
            TYPE_MCONTROL6 => ((raw >> 3) & 0b11) | ((raw >> 21) & 0b1100),
            _ => (raw >> 3) & 0b11,
        }
    }

    pub(super) const fn writable(self) -> usize {
        if self.kind() == TYPE_MCONTROL {
            self.bits() & !(0x3f << MCONTROL_MASKMAX_SHIFT)
        } else {
            self.bits()
        }
    }

    pub(super) fn unused(self) -> bool {
        let count = if self.kind() == TYPE_ICOUNT {
            ICOUNT_COUNT_MASK
        } else {
            0
        };
        !self.0.dmode()
            && (matches!(self.kind(), TYPE_NONE | TYPE_DISABLED)
                || self.writable() & !count == self.kind() << TYPE_SHIFT)
    }
}

/// Validates and converts supervisor `tdata2`/`tdata3` operands to native DXLEN.
pub(super) fn decode_operands(
    control: TriggerControl,
    tdata2: usize,
    tdata3: usize,
    xlen: Xlen,
) -> Result<TriggerRegs> {
    validate_tdata3(tdata3, xlen)?;
    let tdata3 = extra_width(tdata3, xlen, Xlen::NATIVE);
    let tdata2 = if xlen == Xlen::X32 {
        tdata2 as i32 as usize
    } else {
        tdata2
    };
    Ok(TriggerRegs {
        tdata1: control.bits(),
        tdata2,
        tdata3,
    })
}

fn validate_tdata3(tdata3: usize, xlen: Xlen) -> Result<()> {
    let (reserved, mhselect) = match xlen {
        Xlen::X32 => (TEXTRA32_RESERVED, TEXTRA32_MHSELECT_SHIFT),
        Xlen::X64 => (TEXTRA64_RESERVED, TEXTRA64_MHSELECT_SHIFT),
    };
    let extra = tdata3 as u64;
    if extra & reserved != 0 || extra & 0b11 == 0b11 || (extra >> mhselect) & 0b11 == 0b11 {
        return Err(Error::InvalidParam);
    }
    Ok(())
}

fn control_width(word: usize, from: u32, to: u32) -> usize {
    if from == to {
        return word;
    }
    let kind_and_dmode = word >> (from - 5);
    let payload_bits = if kind_and_dmode >> 1 == TYPE_MCONTROL {
        21
    } else {
        27
    };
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
    let word = word as u64;
    match from {
        Xlen::X32 => {
            ((word & 0x3ffff) | (((word >> 18) & 3) << 36) | ((word >> 23) << 48)) as usize
        }
        Xlen::X64 => {
            ((word & 0x3ffff) | (((word >> 36) & 3) << 18) | (((word >> 48) & 0x1ff) << 23))
                as usize
        }
    }
}
