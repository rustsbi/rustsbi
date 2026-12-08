//! Instruction fetches and misaligned data accesses at the interrupted S/U privilege.

use csr::{
    Read,
    standard::isa::{
        privileged::machine::{Mcause, Mstatus, Mtval},
        values::{address::Address, trap::Exception, xlen::Xlen},
    },
};

use super::{Error, Fault, access, decode::ValueKind, frame::TrapInfo};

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

fn load_u8(address: usize, status: usize) -> Result<usize, Error> {
    // SAFETY: `status` restricts privilege to the interrupted S/U context,
    // and `.ex_table` handles access or page faults.
    let result = unsafe { __rustsbi_mprv_load_u8(address, status) };
    if result < 0 {
        Err(capture_fault())
    } else {
        Ok(result as usize)
    }
}

fn store_u8(address: usize, byte: usize, status: usize) -> Result<(), Error> {
    // SAFETY: `status` restricts privilege to the interrupted S/U context,
    // and `.ex_table` handles access or page faults.
    if unsafe { __rustsbi_mprv_store_u8(address, byte, status) } < 0 {
        Err(capture_fault())
    } else {
        Ok(())
    }
}

fn byte_address(base: usize, offset: usize, xlen: Xlen) -> Option<usize> {
    match xlen {
        Xlen::X32 => Some((base as u32).wrapping_add(offset as u32) as i32 as usize),
        Xlen::X64 => base.checked_add(offset),
    }
}

/// Fetches a compressed instruction or the first 32 bits of a longer instruction.
///
/// Reads individual bytes with `MXR` set so execute-only pages can supply them.
/// A load access or page fault is reported as the corresponding instruction fault.
pub(super) fn fetch(info: &TrapInfo, xlen: Xlen) -> Result<(u32, usize), Error> {
    let status = access::status(info, true)?;
    let byte_fn = |offset: usize| -> Result<u32, Error> {
        let address = byte_address(info.epc, offset, xlen).ok_or(Error::Fault(Fault {
            cause: Exception::InstructionAccess,
            address: Address::from_bits(info.epc),
        }))?;
        load_u8(address, status)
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
    };
    let low = byte_fn(0)? | (byte_fn(1)? << 8);
    if low & 3 != 3 {
        return Ok((low, 2));
    }
    Ok((low | (byte_fn(2)? << 16) | (byte_fn(3)? << 24), 4))
}

pub(super) fn read(info: &TrapInfo, kind: ValueKind, xlen: Xlen) -> Result<usize, Error> {
    let status = access::data_status(info, kind, xlen)?;
    let mut value = 0;
    for offset in 0..kind.width() {
        let byte = load_u8(
            byte_address(info.tval, offset, xlen).ok_or(Error::Unsupported)?,
            status,
        )?;
        value |= byte << (8 * offset);
    }
    Ok(value)
}

/// Writes a misaligned value under the original S/U context.
///
/// A fault after the first byte leaves earlier byte stores visible.
pub(super) fn write(
    info: &TrapInfo,
    value: usize,
    kind: ValueKind,
    xlen: Xlen,
) -> Result<(), Error> {
    let status = access::data_status(info, kind, xlen)?;
    for offset in 0..kind.width() {
        store_u8(
            byte_address(info.tval, offset, xlen).ok_or(Error::Unsupported)?,
            (value >> (8 * offset)) & 0xff,
            status,
        )?;
    }
    Ok(())
}
