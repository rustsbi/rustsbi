//! Instruction fetches and misaligned data accesses at the interrupted S/U privilege.

use csr::{
    Read,
    standard::isa::{
        privileged::machine::{Mcause, Mstatus, Mtval},
        values::{
            address::Address,
            status::{Endianness, Privilege},
            trap::Exception,
            xlen::Xlen,
        },
    },
};

use super::{Error, Fault, decode::AccessWidth, frame::TrapInfo};

// Replace MIE, MPP, MPRV, SUM, and MXR while preserving all other `mstatus` bits.
const ACCESS_MASK: usize = (1usize << 3) | (3 << 11) | (7 << 17);

core::arch::global_asm!(
    ".balign 4",
    "__rustsbi_mprv_load_u8:",
    "   csrrci t0, {mstatus}, 8",
    "   li t1, {access_mask}",
    "   not t1, t1",
    "   and t1, t0, t1",
    "   or t1, t1, a1",
    "   .option push",
    "   .option norvc",
    "   csrw {mstatus}, t1",
    "1:",
    "   lbu a0, 0(a0)",
    "   csrw {mstatus}, t0",
    "   ret",
    "2:",
    "   csrw {mstatus}, t0",
    "   li a0, -1",
    "   ret",
    "   .option pop",
    "   .pushsection .ex_table, \"a\", @progbits",
    "   .balign 4",
    "   .long 1b - .",
    "   .long 2b - .",
    "   .popsection",
    "",
    ".balign 4",
    "__rustsbi_mprv_store_u8:",
    "   csrrci t0, {mstatus}, 8",
    "   li t1, {access_mask}",
    "   not t1, t1",
    "   and t1, t0, t1",
    "   or t1, t1, a2",
    "   .option push",
    "   .option norvc",
    "   csrw {mstatus}, t1",
    "1:",
    "   sb a1, 0(a0)",
    "   csrw {mstatus}, t0",
    "   li a0, 0",
    "   ret",
    "2:",
    "   csrw {mstatus}, t0",
    "   li a0, -1",
    "   ret",
    "   .option pop",
    "   .pushsection .ex_table, \"a\", @progbits",
    "   .balign 4",
    "   .long 1b - .",
    "   .long 2b - .",
    "   .popsection",
    mstatus = const Mstatus::NUMBER,
    access_mask = const ACCESS_MASK,
);

unsafe extern "C" {
    fn __rustsbi_mprv_load_u8(address: usize, requested_status: usize) -> isize;
    fn __rustsbi_mprv_store_u8(address: usize, byte: usize, requested_status: usize) -> isize;
}

fn capture_fault() -> Error {
    Error::Fault(Fault {
        cause: Exception::from_code(Mcause::read().bits()),
        address: Address::from_bits(Mtval::read().bits()),
    })
}

/// Encapsulated `mstatus` override for recoverable byte accesses at S/U privilege.
struct LowerModeAccess {
    status: usize,
    xlen: Xlen,
}

impl LowerModeAccess {
    fn new(info: &TrapInfo, fetch_instruction: bool, xlen: Xlen) -> Result<Self, Error> {
        let privilege = info.previous_privilege().ok_or(Error::Unsupported)?;
        let endianness = match privilege {
            Privilege::User => info.status.get(Mstatus::UBE),
            Privilege::Supervisor => info.supervisor_endianness(),
            _ => return Err(Error::Unsupported),
        };
        if info.is_virtualized() || (!fetch_instruction && endianness == Endianness::Big) {
            return Err(Error::Unsupported);
        }
        let mut status = Mstatus::zero();
        status.set(Mstatus::MPP, privilege);
        status.set(Mstatus::SUM, info.status.get(Mstatus::SUM));
        status.set(
            Mstatus::MXR,
            fetch_instruction || info.status.get(Mstatus::MXR),
        );
        status.set(Mstatus::MPRV, true);
        Ok(Self {
            status: status.bits(),
            xlen,
        })
    }

    fn for_instruction(info: &TrapInfo, xlen: Xlen) -> Result<Self, Error> {
        Self::new(info, true, xlen)
    }

    fn for_data(info: &TrapInfo, width: AccessWidth, xlen: Xlen) -> Result<Self, Error> {
        let bytes = width.bytes();
        if bytes > xlen.bytes() || (xlen == Xlen::X64 && info.tval.checked_add(bytes - 1).is_none())
        {
            return Err(Error::Unsupported);
        }
        Self::new(info, false, xlen)
    }

    fn byte_address(&self, base: usize, offset: usize) -> Option<usize> {
        match self.xlen {
            Xlen::X32 => Some((base as u32).wrapping_add(offset as u32) as i32 as usize),
            Xlen::X64 => base.checked_add(offset),
        }
    }

    fn load_u8(&self, address: usize) -> Result<usize, Error> {
        // SAFETY: `self.status` confines MPRV to the interrupted S/U privilege
        // and `.ex_table` restores `mstatus` on fault with `MIE == 0`.
        let value = unsafe { __rustsbi_mprv_load_u8(address, self.status) };
        if value < 0 {
            Err(capture_fault())
        } else {
            Ok(value as usize)
        }
    }

    fn store_u8(&self, address: usize, byte: usize) -> Result<(), Error> {
        // SAFETY: `self.status` confines MPRV to the interrupted S/U privilege
        // and `.ex_table` restores `mstatus` on fault with `MIE == 0`.
        let status = unsafe { __rustsbi_mprv_store_u8(address, byte, self.status) };
        if status < 0 {
            Err(capture_fault())
        } else {
            Ok(())
        }
    }

    fn read_instruction_byte(&self, base: usize, offset: usize) -> Result<u32, Error> {
        let address = self.byte_address(base, offset).ok_or(Error::Fault(Fault {
            cause: Exception::InstructionAccess,
            address: Address::from_bits(base),
        }))?;
        self.load_u8(address)
            .map(|byte| byte as u32)
            .map_err(|error| match error {
                Error::Fault(mut fault) => {
                    fault.cause = match fault.cause {
                        Exception::LoadAccess => Exception::InstructionAccess,
                        Exception::LoadPage => Exception::InstructionPage,
                        other => other,
                    };
                    Error::Fault(fault)
                }
                other => other,
            })
    }

    fn read_data_byte(&self, base: usize, offset: usize) -> Result<usize, Error> {
        let address = self.byte_address(base, offset).ok_or(Error::Unsupported)?;
        self.load_u8(address)
    }

    fn write_data_byte(&self, base: usize, offset: usize, byte: usize) -> Result<(), Error> {
        let address = self.byte_address(base, offset).ok_or(Error::Unsupported)?;
        self.store_u8(address, byte)
    }
}

/// Fetches a compressed instruction or the first 32 bits of a longer instruction.
pub(super) fn fetch(info: &TrapInfo, xlen: Xlen) -> Result<(u32, usize), Error> {
    let access = LowerModeAccess::for_instruction(info, xlen)?;
    let low = access.read_instruction_byte(info.epc, 0)?
        | (access.read_instruction_byte(info.epc, 1)? << 8);
    if low & 3 != 3 {
        return Ok((low, 2));
    }
    Ok((
        low | (access.read_instruction_byte(info.epc, 2)? << 16)
            | (access.read_instruction_byte(info.epc, 3)? << 24),
        4,
    ))
}

pub(super) fn read(info: &TrapInfo, width: AccessWidth, xlen: Xlen) -> Result<usize, Error> {
    let access = LowerModeAccess::for_data(info, width, xlen)?;
    let mut value = 0;
    for offset in 0..width.bytes() {
        let byte = access.read_data_byte(info.tval, offset)?;
        value |= byte << (8 * offset);
    }
    Ok(value)
}

/// Writes a misaligned value under the original S/U context.
pub(super) fn write(
    info: &TrapInfo,
    value: usize,
    width: AccessWidth,
    xlen: Xlen,
) -> Result<(), Error> {
    let access = LowerModeAccess::for_data(info, width, xlen)?;
    for offset in 0..width.bytes() {
        access.write_data_byte(info.tval, offset, (value >> (8 * offset)) & 0xff)?;
    }
    Ok(())
}
