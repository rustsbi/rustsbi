//! Instruction emulation for non-virtualized S/U traps.
//!
//! The saved PC advances only after the emulated operation succeeds.

use csr::{
    Read,
    standard::isa::{
        privileged::{
            machine::{Mcounteren, Misa},
            supervisor::Scounteren,
        },
        unprivileged::Time,
        values::{counter::Counter, status::Privilege, xlen::Xlen},
    },
};

use super::{
    Error,
    decode::{self, TimeWord},
    frame::{TrapFrame, TrapInfo},
    memory,
};
use crate::timer::now as read_time;

pub(super) fn load(frame: &mut TrapFrame, info: &TrapInfo) -> Result<(), Error> {
    let xlen = info.lower_xlen().ok_or(Error::Unsupported)?;
    let (raw, len) = memory::fetch(info, xlen)?;
    let op = decode::load(raw, xlen).ok_or(Error::Unsupported)?;
    let value = memory::read(info, op.kind.width(), xlen)?;
    frame.general.write(op.rd, op.kind.extend(value));
    frame.advance_pc(len, xlen);
    Ok(())
}

pub(super) fn store(frame: &mut TrapFrame, info: &TrapInfo) -> Result<(), Error> {
    let xlen = info.lower_xlen().ok_or(Error::Unsupported)?;
    let (raw, len) = memory::fetch(info, xlen)?;
    let op = decode::store(raw, xlen).ok_or(Error::Unsupported)?;
    memory::write(info, frame.general.read(op.rs2), op.width, xlen)?;
    frame.advance_pc(len, xlen);
    Ok(())
}

pub(super) fn time_read(frame: &mut TrapFrame, info: &TrapInfo) -> Result<(), Error> {
    let xlen = info.lower_xlen().ok_or(Error::Unsupported)?;
    let bits = info.tval as u32;
    let (raw, len) = if bits & 3 == 3 {
        if !matches!((bits >> 20) as u16, Time::NUMBER | Time::HIGH_NUMBER) {
            return Err(Error::Unsupported);
        }
        (bits, 4)
    } else {
        memory::fetch(info, xlen)?
    };
    let op = decode::time_read(raw, xlen).ok_or(Error::Unsupported)?;
    // The originating privilege must have time access through each implemented counter gate.
    let privilege = info.previous_privilege().ok_or(Error::Unsupported)?;
    let machine_counters = Mcounteren::read();
    if !machine_counters.contains(Counter::Time)
        || (privilege == Privilege::User
            && Misa::read().has_extension('S')
            && !Scounteren::read().contains(Counter::Time))
    {
        return Err(Error::Unsupported);
    }
    let Some(ticks) = read_time().map_err(Error::Runtime)? else {
        return Err(Error::Unsupported);
    };
    let value = match xlen {
        Xlen::X32 => {
            let word = match op.word {
                TimeWord::Low => ticks as u32,
                TimeWord::High => (ticks >> 32) as u32,
            };
            // Reduced-XLEN register results fill MXLEN by sign extension.
            word as i32 as usize
        }
        Xlen::X64 => ticks as usize,
    };
    frame.general.write(op.rd, value);
    frame.advance_pc(len, xlen);
    Ok(())
}
