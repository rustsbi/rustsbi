//! Pure instruction decoding for trap emulation.
//!
//! [`ValueKind`] combines access width and signedness for register write-back.
//! Unsupported instructions return `None` for dispatch to forward.

use riscv_csr_spec::standard::isa::unprivileged as user;
use riscv_csr_spec::standard::isa::values::xlen::Xlen;
use riscv_decode::Instruction;

/// Architectural byte width of an emulated integer load or store.
#[repr(usize)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AccessWidth {
    Byte = 1,
    Half = 2,
    Word = 4,
    Double = 8,
}

impl AccessWidth {
    /// Returns the non-zero byte count of this access (`1`, `2`, `4`, or `8`).
    #[inline]
    pub(super) const fn bytes(self) -> usize {
        self as usize
    }
}

/// Transfer width and signedness of an integer memory access.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ValueKind {
    Signed8,
    Unsigned8,
    Signed16,
    Unsigned16,
    Signed32,
    Unsigned32,
    Signed64,
}

impl ValueKind {
    /// Returns the architectural access width.
    pub(super) const fn width(self) -> AccessWidth {
        match self {
            ValueKind::Signed8 | ValueKind::Unsigned8 => AccessWidth::Byte,
            ValueKind::Signed16 | ValueKind::Unsigned16 => AccessWidth::Half,
            ValueKind::Signed32 | ValueKind::Unsigned32 => AccessWidth::Word,
            ValueKind::Signed64 => AccessWidth::Double,
        }
    }

    /// Extends an assembled memory word to the destination register width.
    pub(super) fn extend(self, raw: usize) -> usize {
        match self {
            ValueKind::Signed8 => raw as i8 as usize,
            ValueKind::Unsigned8 => raw as u8 as usize,
            ValueKind::Signed16 => raw as i16 as usize,
            ValueKind::Unsigned16 => raw as u16 as usize,
            ValueKind::Signed32 => raw as i32 as usize,
            ValueKind::Unsigned32 => raw as u32 as usize,
            ValueKind::Signed64 => raw,
        }
    }
}

/// A decoded misaligned load.
pub(super) struct LoadOp {
    /// Destination register for the loaded value.
    pub(super) rd: u8,
    /// Interpretation of the transferred value.
    pub(super) kind: ValueKind,
}

/// A decoded misaligned store.
pub(super) struct StoreOp {
    /// Source register holding the value to store.
    pub(super) rs2: u8,
    /// Architectural store width.
    pub(super) width: AccessWidth,
}

/// Which half of the 64-bit `time` counter is requested by a CSR read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TimeWord {
    Low,
    High,
}

/// A pure `time` read, or `timeh` when the interrupted mode has XLEN=32.
pub(super) struct TimeReadOp {
    pub(super) word: TimeWord,
    pub(super) rd: u8,
}

/// Decodes a 32-bit instruction encoding for an integer load at the interrupted XLEN.
///
/// Floating-point and compressed instructions are forwarded to the supervisor.
pub(super) fn load(raw: u32, xlen: Xlen) -> Option<LoadOp> {
    if raw & 3 != 3 || (xlen == Xlen::X64 && usize::BITS < 64) {
        return None;
    }
    let op = match riscv_decode::decode(raw) {
        Ok(Instruction::Lb(i)) => LoadOp {
            rd: i.rd() as u8,
            kind: ValueKind::Signed8,
        },
        Ok(Instruction::Lbu(i)) => LoadOp {
            rd: i.rd() as u8,
            kind: ValueKind::Unsigned8,
        },
        Ok(Instruction::Lh(i)) => LoadOp {
            rd: i.rd() as u8,
            kind: ValueKind::Signed16,
        },
        Ok(Instruction::Lhu(i)) => LoadOp {
            rd: i.rd() as u8,
            kind: ValueKind::Unsigned16,
        },
        Ok(Instruction::Lw(i)) => LoadOp {
            rd: i.rd() as u8,
            kind: ValueKind::Signed32,
        },
        Ok(Instruction::Lwu(i)) if xlen == Xlen::X64 => LoadOp {
            rd: i.rd() as u8,
            kind: ValueKind::Unsigned32,
        },
        Ok(Instruction::Ld(i)) if xlen == Xlen::X64 => LoadOp {
            rd: i.rd() as u8,
            kind: ValueKind::Signed64,
        },
        _ => return None,
    };
    Some(op)
}

/// Decodes a supported integer store.
pub(super) fn store(raw: u32, xlen: Xlen) -> Option<StoreOp> {
    if raw & 3 != 3 || (xlen == Xlen::X64 && usize::BITS < 64) {
        return None;
    }
    let op = match riscv_decode::decode(raw) {
        Ok(Instruction::Sb(i)) => StoreOp {
            rs2: i.rs2() as u8,
            width: AccessWidth::Byte,
        },
        Ok(Instruction::Sh(i)) => StoreOp {
            rs2: i.rs2() as u8,
            width: AccessWidth::Half,
        },
        Ok(Instruction::Sw(i)) => StoreOp {
            rs2: i.rs2() as u8,
            width: AccessWidth::Word,
        },
        Ok(Instruction::Sd(i)) if xlen == Xlen::X64 => StoreOp {
            rs2: i.rs2() as u8,
            width: AccessWidth::Double,
        },
        _ => return None,
    };
    Some(op)
}

/// Recognizes supported time reads without accessing hardware.
pub(super) fn time_read(raw: u32, xlen: Xlen) -> Option<TimeReadOp> {
    let (csr, rd) = match riscv_decode::decode(raw).ok()? {
        Instruction::Csrrs(i) | Instruction::Csrrc(i) if i.rs1() == 0 => (i.csr(), i.rd()),
        Instruction::Csrrsi(i) | Instruction::Csrrci(i) if i.zimm() == 0 => (i.csr(), i.rd()),
        _ => return None,
    };
    let word = match csr as u16 {
        user::Time::NUMBER => TimeWord::Low,
        user::Time::HIGH_NUMBER if xlen == Xlen::X32 => TimeWord::High,
        _ => return None,
    };
    Some(TimeReadOp { word, rd: rd as u8 })
}
