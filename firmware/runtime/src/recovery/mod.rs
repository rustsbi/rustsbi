//! Runtime readiness check for trap recovery.

use csr::{
    Read,
    standard::isa::{
        privileged::machine::{Mscratch, Mstatus, Mtvec},
        values::vector::VectorMode,
    },
};

/// Checks the current hart's trap vector and scratch state before a recoverable access.
pub(crate) fn is_ready() -> bool {
    let vector = Mtvec::read();
    vector.get(Mtvec::MODE) == Ok(VectorMode::Direct)
        && !Mstatus::read().get(Mstatus::MPRV)
        && Mscratch::read() == 0
}

impl From<csr::AccessError> for crate::Error {
    fn from(error: csr::AccessError) -> Self {
        match error {
            csr::AccessError::IllegalInstruction => Self::IllegalInstruction,
        }
    }
}
